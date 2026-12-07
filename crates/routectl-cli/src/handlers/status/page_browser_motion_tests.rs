// The changed-value mark in a real headless Chrome: a refresh marks exactly
// the figures whose value moved on a node the morph kept, the fade's end
// clears the mark so the next move fades again, a first paint or a view
// switch marks nothing, and reduced motion turns the fade off while the new
// value still shows. `include!`d into a child module of `page::tests`; the
// scenarios live in page_browser_motion_driver.js.

use serde_json::Value;

const MOTION_DRIVER: &str = include_str!("page_browser_motion_driver.js");

const MOTION_BUDGET_MS: u64 = 40_000;

const REDUCED_MOTION: &str = "--force-prefers-reduced-motion";

fn run_motion(
    name: &'static str,
    hash: &'static str,
    snippets: &'static [&'static str],
    switches: &[&str],
) -> Value {
    let scenario = browser::Scenario {
        name,
        hash,
        snippets,
        budget_ms: MOTION_BUDGET_MS,
    };
    browser::run_scenario_with(&scenario, switches).result
}

fn motion_refresh(hash: &'static str, switches: &[&str]) -> Value {
    run_motion("motion-refresh", hash, &[MOTION_DRIVER], switches)
}

fn motion_view_switch(home: &'static str, away: &str) -> Value {
    let set = format!("window.routectlMotionAway = {away:?};");
    let snippets: &'static [&'static str] =
        Box::leak(vec![&*Box::leak(set.into_boxed_str()), MOTION_DRIVER].into_boxed_slice());
    run_motion("motion-view-switch", home, snippets, &[])
}

fn is_meter(fig: &Value) -> bool {
    fig["node"]
        .as_str()
        .is_some_and(|n| n.contains("meter-fill"))
}

fn seen<'a>(round: &'a Value, side: &str) -> &'a Vec<Value> {
    round[side].as_array().expect("a list of kept figures")
}

/// On Accounts, a refresh moves the account windows' figures and meters (the
/// driver rewrites each round's used fraction) while the rest hold: every kept figure whose value moved is marked and starts the fade,
/// and no kept figure whose value held is marked. Positive controls: both
/// sides are non-empty, and a meter is among the moved, kept nodes, so its
/// `--pct` width transitions on the same node.
///
/// Mutation check: drop `markChangedValue` from morphGate -> red (nothing
/// moved is marked).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_a_refresh_marks_the_figures_that_changed_and_no_other() {
    let out = motion_refresh("accounts", &[]);
    let round = &out["round"];

    assert_eq!(
        out["first_paint_marked"], 0,
        "a first paint marked: {out:#}"
    );
    let moved = seen(round, "moved");
    let unmoved = seen(round, "unmoved");
    assert!(!moved.is_empty(), "no kept figure moved: {out:#}");
    assert!(!unmoved.is_empty(), "every kept figure moved: {out:#}");
    for fig in moved {
        assert_eq!(fig["marked"], true, "a moved figure unmarked: {fig:#}");
        assert_eq!(fig["animation"], "changefade", "{fig:#}");
    }
    for fig in unmoved {
        assert_eq!(fig["marked"], false, "a held figure marked: {fig:#}");
    }
    assert!(
        moved.iter().any(is_meter),
        "no meter moved on a kept node: {out:#}"
    );
}

/// A figure that moves again while its fade still runs fades again from the
/// start (a new animation, not the running one), and the fade's end clears
/// the mark. The probe is the first kept figure that moved in the first
/// round; the fade's end is dispatched by the driver, since headless Chrome
/// under virtual time renders too few frames to reach it.
///
/// Mutation checks: drop the `animationend` listener in dash_90_chrome.js ->
/// red (the mark outlives the fade's end); drop the class removal and style
/// flush in markChangedValue -> red (the running fade carries on).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_a_changed_mark_restarts_on_the_next_change_and_clears_at_its_end() {
    let out = motion_refresh("accounts", &[]);
    let second = &out["second_round"];

    assert_eq!(
        second["moved"], true,
        "the probe did not move again: {out:#}"
    );
    assert_eq!(second["marked"], true, "{out:#}");
    assert_eq!(second["fading"], true, "{out:#}");
    assert_eq!(
        second["restarted"], true,
        "the fade did not restart: {out:#}"
    );
    assert_eq!(out["after_end"]["marked"], false, "{out:#}");
}

/// Returning to a view whose sources moved while it was away is a first
/// paint: nothing is marked. Positive control: kept figures on the return
/// carry values that differ from those the pane last showed, so a mark had
/// something to fire on.
///
/// Mutation check: mark changes on every repaint (`var marksChanges = true;`)
/// -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_a_view_switch_marks_no_figure() {
    let out = motion_view_switch("accounts", "config");
    let back = &out["on_return"];

    assert!(
        !seen(back, "moved").is_empty(),
        "no kept figure moved while away: {out:#}"
    );
    assert_eq!(out["on_return_marked"], 0, "{out:#}");
}

/// With the reduced-motion preference forced, every moved figure computes no
/// animation, and the new value is on screen: a meter's `--pct` and a
/// figure's text are the value it moved to.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_reduced_motion_shows_the_new_value_without_the_fade() {
    let out = motion_refresh("accounts", &[REDUCED_MOTION]);
    let moved = seen(&out["round"], "moved");

    assert!(!moved.is_empty(), "no kept figure moved: {out:#}");
    for fig in moved {
        assert_eq!(fig["animation"], "none", "{fig:#}");
    }
    let meter = moved.iter().find(|f| is_meter(f)).expect("a moved meter");
    assert_eq!(meter["pct"], meter["now"], "{meter:#}");
    assert!(
        moved.iter().any(|f| !is_meter(f) && f["text"] == f["now"]),
        "no moved figure shows its new value as text: {out:#}"
    );
}

fn motion_bars(name: &'static str, hash: &'static str, switches: &[&str]) -> Value {
    const HELD: &str = "window.routectlMotionHeld = true;";
    run_motion(name, hash, &[HELD, MOTION_DRIVER], switches)
}

fn bars_of<'a>(out: &'a Value, key: &str) -> &'a Vec<Value> {
    out[key]
        .as_array()
        .unwrap_or_else(|| panic!("no `{key}` bars: {out:#}"))
}

/// Each bar fill a view's first paint draws computes the grow animation;
/// the same fill computes `none` after a refresh that moves nothing, and on
/// each return to its view after the other was shown (a pane shown again
/// after `hidden` would restart any animation still set on it). Accounts is
/// the page's first paint and Now is first painted after a switch to it.
/// Positive controls: each read names fills still on the page, and their
/// values held across the refresh.
///
/// Mutation check: drop the `settleEntrances(parent)` call from morphPanel
/// -> red, naming every later read, both returns among them.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_a_bar_grows_once_on_first_paint() {
    let out = motion_bars("bar-grow-once", "accounts", &[]);

    for first in ["accounts_first", "now_first"] {
        let bars = bars_of(&out, first);
        assert!(!bars.is_empty(), "`{first}` drew no bar: {out:#}");
        for bar in bars {
            assert_eq!(bar["animation"], "bar-grow", "`{first}`: {bar:#}");
        }
    }
    let mut grew_again = Vec::new();
    for (first, later) in [
        ("accounts_first", "accounts_refresh"),
        ("accounts_first", "accounts_return"),
        ("now_first", "now_refresh"),
        ("now_first", "now_return"),
    ] {
        let was = bars_of(&out, first);
        let bars = bars_of(&out, later);
        assert_eq!(bars.len(), was.len(), "{out:#}");
        for (bar, before) in bars.iter().zip(was) {
            assert_eq!(bar["connected"], true, "`{later}` lost a fill: {bar:#}");
            assert_eq!(bar["pct"], before["pct"], "`{later}` moved: {bar:#}");
        }
        if bars.iter().any(|b| b["animation"] != "none") {
            grew_again.push(later);
        }
    }
    assert_eq!(grew_again, Vec::<&str>::new(), "bars grew again: {out:#}");
}

/// A switch away from Accounts and straight back inside the first grow,
/// with no answer from any source in between, ends the grow: every first
/// fill computes `none` on the return. Positive controls: the first fills
/// were still growing when the switch was made, and they are the same fills
/// at the same values on the return.
///
/// Mutation check: drop the `stopEntrances(pane)` call from paintTabs -> red
/// (the return computes `bar-grow`).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_a_quick_switch_back_does_not_grow_a_bar_again() {
    let out = motion_bars("bar-grow-quick-switch", "accounts", &[]);

    assert_eq!(out["answers_before"], out["answers_after"], "{out:#}");
    let first = bars_of(&out, "first");
    assert!(!first.is_empty(), "no first bar: {out:#}");
    assert!(
        out["growing_at_switch"].as_u64().is_some_and(|n| n > 0),
        "positive control: no fill was growing at the switch: {out:#}"
    );
    let back = bars_of(&out, "on_return");
    assert_eq!(back.len(), first.len(), "{out:#}");
    for (bar, before) in back.iter().zip(first) {
        assert_eq!(bar["connected"], true, "{bar:#}");
        assert_eq!(bar["pct"], before["pct"], "{bar:#}");
        assert_eq!(bar["animation"], "none", "grew again: {bar:#}");
    }
}

/// A first paint's fills stop growing once the grow has run its length even
/// when no answer comes to morph the view: read after `--dur-enter` with no
/// answer from any source in between, every fill computes `none`. Positive
/// control: the fills were growing when first read.
///
/// Mutation check: drop the settle timer from settleEntrances -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_a_bar_settles_at_the_end_of_its_grow_without_a_refresh() {
    let out = motion_bars("bar-grow-settles-alone", "accounts", &[]);

    assert_eq!(out["answers_before"], out["answers_after"], "{out:#}");
    assert!(
        out["growing_at_first"].as_u64().is_some_and(|n| n > 0),
        "positive control: no fill was growing at first: {out:#}"
    );
    let after = bars_of(&out, "after");
    assert!(!after.is_empty(), "{out:#}");
    for bar in after {
        assert_eq!(bar["animation"], "none", "still growing: {bar:#}");
    }
}

/// The grow starts from nothing: with every grow held at its start, each
/// first-paint fill on Accounts and on Now computes the grow and is drawn at
/// about zero width. Positive control: some fill has a value above a few
/// percent, so a fill drawn at its value would differ.
///
/// Mutation check: make `@keyframes bar-grow` start at `scaleX(1)` -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_a_bar_grow_starts_at_zero_width() {
    for hash in ["accounts", "now"] {
        let out = motion_bars("bar-grow-start", hash, &[]);
        let bars = bars_of(&out, "first");

        assert!(
            bars.iter()
                .any(|b| b["pct"].as_f64().is_some_and(|p| p > 5.0)),
            "{hash}: no bar above 5%: {out:#}"
        );
        for bar in bars {
            assert_eq!(bar["animation"], "bar-grow", "{hash}: {bar:#}");
            let drawn = bar["drawn_pct"].as_f64().expect("a track with a width");
            assert!(drawn < 0.5, "{hash}: drawn before its grow: {bar:#}");
        }
    }
}

/// With the reduced-motion preference forced, the first paint of Accounts
/// and of Now draws every bar at its value at once: no animation, and the
/// fill covers its value's share of the track. Positive control: some bar
/// has a value above zero, so a fill held at zero width would differ.
///
/// Mutation check: drop `.bar-grow` from the reduced-motion block in
/// dash_tabs.css -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_reduced_motion_draws_every_bar_at_its_value_at_once() {
    for hash in ["accounts", "now"] {
        let out = motion_bars("bar-grow-reduced", hash, &[REDUCED_MOTION]);
        let bars = bars_of(&out, "first");

        assert!(
            bars.iter()
                .any(|b| b["pct"].as_f64().is_some_and(|p| p > 0.0)),
            "{hash}: no bar above zero: {out:#}"
        );
        for bar in bars {
            assert_eq!(bar["animation"], "none", "{hash}: {bar:#}");
            let pct = bar["pct"].as_f64().expect("a value");
            let drawn = bar["drawn_pct"].as_f64().expect("a track with a width");
            assert!((drawn - pct).abs() < 1.0, "{hash}: {bar:#}");
        }
    }
}

/// A needs-attention item slides in only when its id enters the list: Now's
/// and Doctor's first paints run the entrance, a switch from Now to Traffic
/// and back, from Doctor back to Now, and from Now back to Doctor run none
/// at 0 ms after the switch, and an item under a key no earlier answer had
/// runs it when a refresh draws it, while the items already listed do not.
///
/// Mutation checks: drop the `.attn-item` row from ENTRANCES in
/// dash_50_dom.js -> red (every switch back replays it); drop the
/// `settleEntrances(parent)` call from morphPanel -> red (the switch back
/// from Traffic replays it).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_an_attention_item_enters_once_not_on_a_switch_back() {
    let out = run_motion("attn-enter", "now", &[MOTION_DRIVER], &[]);

    assert!(out["now_items"].as_u64() >= Some(1), "{out:#}");
    for first in ["now_first", "doctor_first"] {
        assert!(
            out[first].as_u64() >= Some(1),
            "positive control: `{first}` ran no entrance: {out:#}"
        );
    }
    for back in ["after_traffic", "after_doctor", "doctor_return"] {
        assert_eq!(out[back], 0, "`{back}` replayed the entrance: {out:#}");
    }
    let refresh = &out["refresh"];
    assert_eq!(refresh["new_items"], 1, "{out:#}");
    assert_eq!(refresh["new_entering"], 1, "the new item: {out:#}");
    assert_eq!(refresh["entering"], 1, "only the new item: {out:#}");
}

/// With the reduced-motion preference forced, no attention item runs an
/// entrance: not on first paint and not when a refresh adds one.
///
/// Mutation check: drop `.attn-enter` from the reduced-motion block in
/// dash_components.css -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_reduced_motion_shows_an_attention_item_at_once() {
    let out = run_motion("attn-enter", "now", &[MOTION_DRIVER], &[REDUCED_MOTION]);

    assert_eq!(out["now_first"], 0, "{out:#}");
    assert_eq!(out["doctor_first"], 0, "{out:#}");
    assert_eq!(out["refresh"]["new_items"], 1, "{out:#}");
    assert_eq!(out["refresh"]["new_entering"], 0, "{out:#}");
}
