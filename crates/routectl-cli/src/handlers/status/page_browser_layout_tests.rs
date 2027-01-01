// Every figure readable in full in a real headless Chrome, at the widths the
// page supports and at 1440 px with the text doubled (a 32 px default font in
// the browser profile; the page sizes its type in rem). `include!`d into a
// child module of `page::tests`; the scenario lives in
// page_browser_layout_driver.js.

use serde_json::{Value, json};

const LAYOUT_DRIVER: &str = include_str!("page_browser_layout_driver.js");

const LAYOUT_BUDGET_MS: u64 = 40_000;

const VERDICT_OUTAGE_BUDGET_MS: u64 = 90_000;

/// The views whose figures the checks read, each at the address that shows
/// its densest content.
const VIEWS: &[(&str, &str)] = &[
    ("now", "now?range=week"),
    ("accounts", "accounts"),
    ("traffic", "traffic?range=week&group=alias"),
    ("models", "models"),
    ("config", "config"),
    ("doctor", "doctor"),
];

/// One browser setup: the window and the profile's default font size.
pub(super) struct Setup {
    pub(super) name: &'static str,
    pub(super) width: u32,
    pub(super) font_px: u32,
}

pub(super) const TEXT_200: Setup = Setup {
    name: "1440 px, 200% text",
    width: 1440,
    font_px: 32,
};

pub(super) const DEFAULT_TEXT: Setup = Setup {
    name: "1440 px, default text",
    width: 1440,
    font_px: 16,
};

pub(super) const FLOOR: Setup = Setup {
    name: "720 px, default text",
    width: 720,
    font_px: 16,
};

fn run_layout(setup: &Setup, hash: &'static str) -> Value {
    run_in_setup(setup, "layout-check", hash, LAYOUT_BUDGET_MS)
}

/// One driver scenario in the setup's window and text size.
fn run_in_setup(setup: &Setup, name: &'static str, hash: &'static str, budget_ms: u64) -> Value {
    let scenario = browser::Scenario {
        name,
        hash,
        snippets: &[LAYOUT_DRIVER],
        budget_ms,
    };
    let window = format!("--window-size={},900", setup.width);
    let preferences = json!({ "webkit": { "webprefs": { "default_font_size": setup.font_px } } });
    browser::run_scenario_in_profile(&scenario, &[&window], &preferences).result
}

fn list<'a>(audit: &'a Value, key: &str) -> &'a Vec<Value> {
    audit[key].as_array().expect("a list in the audit")
}

/// The view as the setup drew it, and nothing hides text: no box cuts off
/// text it cannot fit (a truncated name carrying its full text in a title is
/// the one allowance), no scroller other than a wide table inside its card is
/// out of keyboard reach, no two text runs
/// in a stat row draw over each other, and every fix command fits its box.
/// Positive controls: the page really ran at the setup's text size and width,
/// the audit read elements carrying digits, Traffic drew its group rows, and
/// the view carried a fix command where one is expected, and Now drew its
/// account meters, and Config held its priced model's detail open beside
/// its pool members.
fn assert_readable(setup: &Setup, view: &str, out: &Value) {
    let at = format!("{view} at {}", setup.name);
    assert_eq!(out["view"], view, "{at}");
    assert_eq!(
        out["root_font_px"].as_f64(),
        Some(f64::from(setup.font_px)),
        "{at}: the profile's font size did not apply"
    );
    assert_eq!(
        out["inner_width"].as_u64(),
        Some(u64::from(setup.width)),
        "{at}"
    );
    assert_eq!(
        out["page_scrolls_sideways"], false,
        "{at}: the page scrolls sideways"
    );
    for part in ["strip", "body"] {
        let audit = &out[part];
        assert!(
            audit["digit_elements"].as_u64().unwrap_or(0) > 0,
            "{at}: the {part} audit read no figure: {audit:#}"
        );
        assert_eq!(
            list(audit, "hidden"),
            &Vec::<Value>::new(),
            "{at}: the {part} hides text"
        );
        assert_eq!(
            list(audit, "collisions"),
            &Vec::<Value>::new(),
            "{at}: text in a stat row overlaps"
        );
    }
    if view == "now" {
        assert!(
            out["glance_meters"].as_u64().unwrap_or(0) > 0,
            "{at}: Now drew no account meter: {out:#}"
        );
    }
    if view == "config" {
        assert_eq!(
            out["config_open_details"], 1,
            "{at}: the priced model's detail was not open: {out:#}"
        );
        assert!(
            out["config_pool_members"].as_u64().unwrap_or(0) > 0,
            "{at}: Config drew no pool member: {out:#}"
        );
    }
    let body = &out["body"];
    if view == "traffic" {
        assert!(
            out["traffic_rows"].as_u64().unwrap_or(0) > 0,
            "{at}: Traffic drew no group row: {out:#}"
        );
    }
    if view == "doctor" {
        let fixes = list(body, "fixes");
        assert!(!fixes.is_empty(), "{at}: no fix command was measured");
        for fix in fixes {
            assert_eq!(fix["hidden_overflow"], false, "{at}: {fix:#}");
            assert_eq!(fix["box_inside_card"], true, "{at}: {fix:#}");
        }
    }
}

/// Every table scroller in the view is a region the keyboard can stop on,
/// announced by its table's caption, and so is every one too wide for its
/// card. Returns how many of each the view held.
fn assert_tables_named(setup: &Setup, view: &str, out: &Value) -> (usize, usize) {
    let at = format!("{view} at {}", setup.name);
    let body = &out["body"];
    let named = |t: &Value| {
        let name = t["name"].as_str().unwrap_or("");
        assert!(
            !name.is_empty(),
            "{at}: a table scroller has no name: {t:#}"
        );
        assert_eq!(t["caption"].as_str(), Some(name), "{at}: {t:#}");
        assert_eq!(t["role"], "region", "{at}: {t:#}");
        assert_eq!(t["self_focusable"], true, "{at}: {t:#}");
    };
    list(body, "tables").iter().for_each(named);
    list(body, "table_scrollers").iter().for_each(named);
    (
        list(body, "tables").len(),
        list(body, "table_scrollers").len(),
    )
}

/// Checks every view and returns how many table scrollers they held in all,
/// and how many of those were too wide for their card.
fn assert_views_readable(setup: &Setup) -> (usize, usize) {
    let mut totals = (0, 0);
    for (view, hash) in VIEWS {
        let out = run_layout(setup, hash);
        assert_readable(setup, view, &out);
        let (tables, scrolling) = assert_tables_named(setup, view, &out);
        totals = (totals.0 + tables, totals.1 + scrolling);
    }
    totals
}

/// At 1440 px with the text doubled, every view (Traffic over a week, grouped
/// by alias) shows every figure, label and fix command in full, the figures
/// widened to the magnitudes a real ledger produces.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_figures_read_in_full_at_double_text_size() {
    assert_views_readable(&TEXT_200);
}

/// The same views hold at the default text size, so the reflow for large
/// text does not cost the common case.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_figures_read_in_full_at_default_text_size() {
    assert_views_readable(&DEFAULT_TEXT);
}

/// At the 720 px floor the same views still show everything and the page
/// does not scroll sideways. A table too wide for its card scrolls inside
/// it, and that scroller takes keyboard focus itself (axe
/// scrollable-region-focusable) as a region named by its table's caption,
/// as does every other table scroller on every view. Positive control: the
/// views held table scrollers, and at least one scrolled at this width.
///
/// Mutation check: drop the `tabIndex` line from `tableScroll` -> red (the
/// too-wide tables become unreachable scrollers).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_figures_read_in_full_at_the_narrow_floor() {
    let (tables, scrolling) = assert_views_readable(&FLOOR);
    assert!(tables > 0, "no view held a table scroller");
    assert!(scrolling > 0, "no table scrolled inside its card at 720 px");
}

fn run_verdict_outage(setup: &Setup) -> Value {
    run_in_setup(
        setup,
        "layout-verdict-outage",
        "now",
        VERDICT_OUTAGE_BUDGET_MS,
    )
}

/// Through an outage the strip alone says the daemon cannot be reached (no
/// banner), and at 1440 px with the text doubled the sentence keeps its own
/// line rather than being squeezed into a column beside the note: it reads
/// on one line, as at the default size. Positive control: at 200% text the
/// note, link and figures do not all fit beside the sentence, so part of
/// the strip wraps to a row below it.
///
/// Mutation check: drop `flex-wrap: wrap` from `.verdict-lead` -> red (the
/// sentence wraps beside the note).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_the_outage_strip_keeps_the_sentence_whole_at_double_text_size() {
    let default = run_verdict_outage(&DEFAULT_TEXT);
    let doubled = run_verdict_outage(&TEXT_200);

    for (setup, out) in [(&DEFAULT_TEXT, &default), (&TEXT_200, &doubled)] {
        let at = setup.name;
        assert_eq!(
            out["root_font_px"].as_f64(),
            Some(f64::from(setup.font_px)),
            "{at}: {out:#}"
        );
        assert_eq!(out["banner_hidden"], true, "{at}: {out:#}");
        assert_eq!(out["link_text"], "See Accounts", "{at}: {out:#}");
    }
    assert_eq!(default["text_lines"], 1, "{default:#}");
    assert_eq!(
        doubled["text_lines"], default["text_lines"],
        "the doubled sentence wraps: {doubled:#}"
    );
    assert_eq!(
        doubled["lead_rows_wrapped"], true,
        "positive control: the doubled strip had to wrap: {doubled:#}"
    );
}

const MIDDLE: Setup = Setup {
    name: "1024 px, default text",
    width: 1024,
    font_px: 16,
};

/// The four setups every top bar check runs in.
const TOP_BAR_SETUPS: [&Setup; 4] = [&FLOOR, &MIDDLE, &DEFAULT_TEXT, &TEXT_200];

/// How far apart two layout readings may sit and still be the same length:
/// the browser rounds a box to a fraction of a pixel.
pub(super) const LAYOUT_SLACK_PX: f64 = 0.5;

fn px(out: &Value, path: &[&str]) -> f64 {
    path.iter()
        .fold(out, |v, key| &v[*key])
        .as_f64()
        .unwrap_or_else(|| panic!("no number at {path:?}: {out:#}"))
}

fn assert_ran_in(setup: &Setup, out: &Value) {
    let at = setup.name;
    assert_eq!(
        out["root_font_px"].as_f64(),
        Some(f64::from(setup.font_px)),
        "{at}: {out:#}"
    );
    assert_eq!(
        out["inner_width"].as_u64(),
        Some(u64::from(setup.width)),
        "{at}"
    );
}

/// Scrolled 2000 px down a view, the top bar is still at the top of the
/// window, with the verdict line above the tab bar inside it, and the range
/// picker, Refresh and the poll indicator ride in it, at every supported
/// width and at 200% text. Positive control: the page did scroll that far.
///
/// Mutation check: drop `position: sticky` from `.topbar` -> red (the bar
/// scrolls away).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_the_top_bar_stays_on_top_with_the_verdict_above_the_tabs() {
    for setup in TOP_BAR_SETUPS {
        let out = run_in_setup(setup, "layout-topbar-scrolled", "doctor", LAYOUT_BUDGET_MS);

        let at = setup.name;
        assert_ran_in(setup, &out);
        assert!(
            px(&out, &["scroll_y"]) >= 2000.0,
            "{at}: premise, the page scrolled: {out:#}"
        );
        assert_eq!(out["topbar_position"], "sticky", "{at}: {out:#}");
        assert_eq!(out["tabbar_position"], "static", "{at}: {out:#}");
        assert_eq!(out["controls_in_bar"], true, "{at}: {out:#}");
        assert!(
            px(&out, &["topbar", "top"]).abs() <= LAYOUT_SLACK_PX,
            "{at}: {out:#}"
        );
        assert!(
            px(&out, &["verdict", "bottom"]) <= px(&out, &["tabbar", "top"]) + LAYOUT_SLACK_PX,
            "{at}: the verdict is not above the tabs: {out:#}"
        );
        assert!(
            px(&out, &["tabbar", "bottom"]) <= px(&out, &["topbar", "bottom"]) + LAYOUT_SLACK_PX,
            "{at}: the tabs are not inside the top bar: {out:#}"
        );
    }
}

/// The tab list's content fits its box up and down at every supported width
/// and at 200% text, and the list scrolls only sideways, so it draws no
/// vertical scrollbar where browsers always show one. Positive control: the
/// list was laid out (a height above zero).
///
/// Mutation checks: drop `overflow-y: hidden` from `.tabbar` -> red (the
/// list scrolls up and down); put back the tab's one-hairline negative
/// bottom margin -> red (its content is a pixel taller than its box).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_the_tab_list_has_nothing_to_scroll_up_and_down() {
    for setup in TOP_BAR_SETUPS {
        let out = run_in_setup(setup, "layout-topbar-scrolled", "doctor", LAYOUT_BUDGET_MS);

        let at = setup.name;
        assert_ran_in(setup, &out);
        let fit = &out["tab_list"];
        let client = px(fit, &["client_height"]);
        assert!(
            client > 0.0,
            "{at}: premise, the list was laid out: {out:#}"
        );
        assert!(
            px(fit, &["scroll_height"]) <= client,
            "{at}: the tab list's content is taller than its box: {out:#}"
        );
        assert_eq!(fit["overflow_y"], "hidden", "{at}: {out:#}");
    }
}

/// The page's scroll-padding-top is the top bar's height as drawn, at every
/// supported width and at 200% text, and it follows the bar when a verdict
/// long enough to wrap makes the bar taller. Positive control: the long
/// verdict did wrap and the bar did grow.
///
/// Mutation check: replace the measured value in trackTopbarHeight with a
/// fixed `'92px'` -> red (at 200% text the bar is taller than 92 px).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_the_bar_height_feeds_scroll_padding() {
    for setup in TOP_BAR_SETUPS {
        let out = run_in_setup(
            setup,
            "layout-topbar-padding",
            "now",
            VERDICT_OUTAGE_BUDGET_MS,
        );

        let at = setup.name;
        assert_ran_in(setup, &out);
        for reading in ["first", "wrapped"] {
            let height = px(&out, &[reading, "bar_height"]);
            let padding = px(&out, &[reading, "scroll_padding"]);
            assert!(
                (height - padding).abs() <= LAYOUT_SLACK_PX,
                "{at}, {reading} verdict: padding {padding} for a {height} px bar: {out:#}"
            );
        }
        assert!(
            px(&out, &["wrapped", "verdict_lines"]) > px(&out, &["first", "verdict_lines"]),
            "{at}: premise, the long verdict wraps: {out:#}"
        );
        assert!(
            px(&out, &["wrapped", "bar_height"]) > px(&out, &["first", "bar_height"]),
            "{at}: premise, the bar grew: {out:#}"
        );
    }
}

/// The default-text widths the top bar keeps one height at whatever the
/// verdict says.
const VERDICT_LENGTH_SETUPS: [&Setup; 2] = [&MIDDLE, &DEFAULT_TEXT];

/// At 1024 and 1440 px the top bar is as tall under a long verdict as under
/// a short one, and the range picker and Refresh stay where they were:
/// they never share a line with the verdict. Below 80em (1024 px) the
/// verdict keeps room for a second line under a one-line sentence; from
/// 80em (1440 px) it is one line tall. Positive controls: both verdicts
/// read on one line and the long one is more than three times as wide.
///
/// Mutation checks: put the range picker, Refresh and the poll indicator
/// back in the verdict line (`.verdict-side`, with its CSS) -> red at
/// 1024 px (the bar grows with the verdict); move `#viewctl` into
/// `.verdict` keeping the new CSS -> red; drop the two-line `min-height`
/// on `.verdict-lead` -> red at 1024 px; drop its reset from 80em -> red
/// at 1440 px.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_the_top_bar_height_does_not_follow_the_verdict_length() {
    for setup in VERDICT_LENGTH_SETUPS {
        let out = run_in_setup(
            setup,
            "layout-topbar-verdicts",
            "now",
            VERDICT_OUTAGE_BUDGET_MS,
        );

        let at = setup.name;
        assert_ran_in(setup, &out);
        let lines_kept = if setup.name == MIDDLE.name { 2.0 } else { 1.0 };
        for reading in ["short", "long"] {
            assert_eq!(
                out[reading]["verdict_lines"], 1,
                "{at}: premise, the {reading} verdict is one line: {out:#}"
            );
            assert!(
                (px(&out, &[reading, "lead_lines_tall"]) - lines_kept).abs() < 0.05,
                "{at}: the {reading} verdict is not {lines_kept} lines tall: {out:#}"
            );
        }
        assert!(
            px(&out, &["long", "verdict_width"]) > 3.0 * px(&out, &["short", "verdict_width"]),
            "{at}: premise, the long verdict is long: {out:#}"
        );
        for keys in [
            &["bar_height"][..],
            &["picker", "left"],
            &["picker", "top"],
            &["refresh", "left"],
            &["refresh", "top"],
        ] {
            let read = |reading: &str| {
                let path: Vec<&str> = std::iter::once(reading)
                    .chain(keys.iter().copied())
                    .collect();
                px(&out, &path)
            };
            assert!(
                (read("short") - read("long")).abs() <= LAYOUT_SLACK_PX,
                "{at}: {keys:?} moved with the verdict: {out:#}"
            );
        }
    }
}

/// The controls each reading compares, by the key the driver reports them
/// under.
const CONTROLS: [&str; 4] = ["poll", "refresh", "slot", "trigger"];

/// The states the controls are read in, after the outage the run starts in.
const CONTROL_STATES: [&str; 6] = [
    "clean",
    "numeric",
    "two_digit",
    "long_count",
    "long_verdict",
    "windowless",
];

/// The default-text setups, whose right offsets must agree across widths.
const DEFAULT_TEXT_SETUPS: [&Setup; 3] = [&FLOOR, &MIDDLE, &DEFAULT_TEXT];

/// Whether two readings are the same length within the layout slack.
fn same_px(a: f64, b: f64) -> bool {
    (a - b).abs() <= LAYOUT_SLACK_PX
}

/// The premises of one run: it ran in the setup, the outage showed the
/// reconnecting label and no badge, the clean state showed none, the
/// numeric badges widened the tab strip and the two-digit ones widened it
/// more, the slot held the long count and the windowless word in full, and
/// the long verdict wrapped.
fn assert_control_premises(setup: &Setup, out: &Value) {
    let at = setup.name;
    assert_ran_in(setup, out);
    let outage = &out["outage"];
    let clean = &out["clean"];
    assert_eq!(
        outage["badges"],
        json!([]),
        "{at}: an outage before any answer badges no tab: {out:#}"
    );
    assert!(
        px(&out["wide_badges"], &["tabs", "scroll_width"])
            > px(&out["numeric"], &["tabs", "scroll_width"]),
        "{at}: positive control, the wide badges widened the strip: {out:#}"
    );
    assert!(
        outage["poll_label"]["text"]
            .as_str()
            .is_some_and(|t| t.starts_with("Reconnecting")),
        "{at}: {out:#}"
    );
    assert_eq!(clean["badges"], json!([]), "{at}: {out:#}");
    assert!(
        px(outage, &["poll_label", "scroll_width"]) > px(clean, &["poll_label", "scroll_width"]),
        "{at}: positive control, the reconnecting label is wider: {out:#}"
    );
    assert!(
        px(&out["numeric"], &["tabs", "scroll_width"]) > px(clean, &["tabs", "scroll_width"]),
        "{at}: positive control, the badges widened the tab strip: {out:#}"
    );
    assert!(
        out["two_digit"]["badges"].as_array().is_some_and(|b| b
            .iter()
            .filter(|b| b.as_str().is_some_and(|t| t.len() == 2))
            .count()
            >= 2),
        "{at}: premise, two badges hold two digits: {out:#}"
    );
    assert!(
        px(&out["two_digit"], &["tabs", "scroll_width"])
            > px(&out["numeric"], &["tabs", "scroll_width"]),
        "{at}: positive control, the two-digit badges widened the strip: {out:#}"
    );
    assert_eq!(
        out["long_count"]["slot_text"], "987.7K req",
        "{at}: {out:#}"
    );
    assert_eq!(
        out["windowless"]["slot_text"], "Current state",
        "{at}: {out:#}"
    );
    assert_eq!(
        out["windowless"]["trigger_windowless"], "true",
        "{at}: {out:#}"
    );
    assert!(
        px(&out["long_verdict"], &["verdict_lines"]) > px(clean, &["verdict_lines"]),
        "{at}: premise, the long verdict wraps: {out:#}"
    );
}

/// In one run, every state keeps the controls in the tabs row, at the
/// clean state's right offset and top, right of the tab strip, with the
/// poll label's full text in the title of what a pointer on the poll dot
/// hovers (the label may be cut to nothing), and the slot's text uncut.
fn assert_controls_hold_across_states(setup: &Setup, out: &Value) {
    let at = setup.name;
    let clean = &out["clean"];
    for state in std::iter::once("outage")
        .chain(CONTROL_STATES)
        .chain(["wide_badges"])
    {
        let seen = &out[state];
        assert_eq!(seen["parent"], "tabrow", "{at}, {state}: {out:#}");
        assert_eq!(seen["slot_fits"], true, "{at}, {state}: {out:#}");
        assert_eq!(
            seen["poll_label"]["in_poll"], true,
            "{at}, {state}: {out:#}"
        );
        assert_eq!(
            seen["poll_label"]["hover_title"], seen["poll_label"]["text"],
            "{at}, {state}: {out:#}"
        );
        assert!(
            px(seen, &["poll", "left"]) >= px(seen, &["tabs", "right"]) - LAYOUT_SLACK_PX,
            "{at}, {state}: the controls overlap the tabs: {out:#}"
        );
        for control in CONTROLS {
            for key in ["right_offset", "top"] {
                assert!(
                    same_px(px(seen, &[control, key]), px(clean, &[control, key])),
                    "{at}, {state}: the {control} {key} moved: {out:#}"
                );
            }
        }
    }
    for state in ["outage", "numeric", "two_digit", "long_count"] {
        assert!(
            same_px(px(&out[state], &["bar_height"]), px(clean, &["bar_height"])),
            "{at}, {state}: the bar height changed: {out:#}"
        );
    }
    assert!(
        same_px(
            px(&out["wide_badges"], &["bar_height"]),
            px(&out["long_verdict"], &["bar_height"])
        ),
        "{at}: the wide badges changed the bar height: {out:#}"
    );
    assert_eq!(
        out["focused_last_tab_in_view"], true,
        "{at}: a focused tab is out of view: {out:#}"
    );
}

/// The least room the tab strip keeps at 720 px past its six tabs, against
/// the most it can take (its width once the wide badges overflow it).
/// Measured at 720 px, default text, on this harness's system-ui: 432 px of
/// room, 14 px spare with the dense case's badges (6, 3, 6) and 6 px with
/// two-digit ones (42, 3, 42); this leaves room for a font a few px wider.
const TAB_FIT_MARGIN_PX: f64 = 4.0;

/// Whether a tab strip reading holds more than its box shows.
fn overflows(tabs: &Value) -> bool {
    px(tabs, &["scroll_width"]) > px(tabs, &["client_width"])
}

/// The tab strip fades an edge exactly while tabs lie past it: no mask
/// while the six tabs fit, the right edge while the wide badges push tabs
/// past it, the left edge alone once focus has scrolled the strip to its
/// end, and the right edge alone again once focus is back on the first tab.
fn assert_tab_overflow_cue(setup: &Setup, out: &Value) {
    let at = setup.name;
    for state in std::iter::once("outage").chain(CONTROL_STATES).chain([
        "wide_badges",
        "focused",
        "focused_first",
    ]) {
        let tabs = &out[state]["tabs"];
        let mask = tabs["mask"].as_str().expect("the strip's mask");
        assert_eq!(
            mask != "none",
            overflows(tabs),
            "{at}, {state}: the fade does not follow the overflow: {tabs:#}"
        );
    }
    for (state, start, end) in [
        ("wide_badges", false, true),
        ("focused", true, false),
        ("focused_first", false, true),
    ] {
        let tabs = &out[state]["tabs"];
        if !overflows(tabs) {
            continue;
        }
        assert_eq!(
            (tabs["fades_start"].as_bool(), tabs["fades_end"].as_bool()),
            (Some(start), Some(end)),
            "{at}, {state}: the faded edge is not the one tabs lie past: {tabs:#}"
        );
    }
}

/// At 720, 1024 and 1440 px and at 1440 px with 200% text, the poll
/// indicator, Refresh, the count slot and the range button sit at the right
/// end of the tabs row, in it, and do not move through an outage (the poll
/// label reconnecting through the real back-off) and its recovery, numeric
/// badges, two-digit badges, a long count, a wrapping verdict, a windowless
/// view and badges too wide for the strip: each control's distance from the
/// window's right edge and its top over the tabs row stay as in the clean
/// state, and the bar is as tall with badges as without. Across the
/// default-text widths each control keeps one right offset. At 720 px all
/// six tabs fit with no badges, with the dense case's badges (one digit on
/// Now and Doctor) and with two-digit badges there, each with at least
/// `TAB_FIT_MARGIN_PX` to spare; the wide badges overflow the strip, which
/// then fades the edge tabs lie past (assert_tab_overflow_cue), focusing
/// Doctor scrolls it into view, and focusing Now again scrolls the strip
/// back to its start. Hovering the poll dot shows the poll label's full
/// text, also at 720 px where the label is cut to nothing. Positive
/// controls: see assert_control_premises.
///
/// Mutation checks: move `#viewctl` under the bar below 80em -> red (at 720
/// and 1024 px); `.range-slot` `width: auto` -> red (the long count moves
/// Refresh and the poll); the tabs' column `max-content` without
/// `minmax(0, ...)` -> red (the badged tabs push the controls out at 720
/// px); `flex-wrap: wrap` on `.viewctl` -> red (the reconnecting label wraps
/// the controls at 720 px); drop the `revealTab` focus listener in initTabs
/// -> red (a focused Doctor tab stays cut off); line a tab up against the
/// strip's border box in revealTab (no padding) -> red (focusing Now leaves
/// the strip scrolled, its start faded); put the badge's side padding back
/// to `calc(var(--sp-1) + var(--sp-hair))`, the tab's inner gap back to
/// `var(--sp-1)` or the poll's gap back on `.poll` -> red (the two-digit
/// badges overflow at 720 px); drop the `markTabOverflow()` call in
/// syncTabBadges -> red (no fade on the wide badges); drop the
/// `.tabbar--more-end` rule -> red; drop the `markTabOverflow()` call in
/// revealTab -> red (the right edge still fades once focus scrolled to the
/// end); set the poll title on `#poll-label` again -> red (the dot's hover
/// shows no title).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_the_view_controls_hold_one_place_at_every_width_and_state() {
    let mut offsets: Vec<(&str, Value)> = Vec::new();
    for setup in TOP_BAR_SETUPS {
        let out = run_in_setup(
            setup,
            "layout-controls-place",
            "now",
            VERDICT_OUTAGE_BUDGET_MS,
        );

        assert_control_premises(setup, &out);
        assert_controls_hold_across_states(setup, &out);
        assert_tab_overflow_cue(setup, &out);
        if setup.name == FLOOR.name {
            let start = &out["wide_badges"]["tabs"];
            assert!(
                overflows(start) && px(start, &["scroll_left"]) == 0.0,
                "premise, the wide badges overflow the strip, unscrolled: {out:#}"
            );
            let room = px(start, &["client_width"]);
            for state in ["clean", "numeric", "two_digit"] {
                let tabs = &out[state]["tabs"];
                let spare = room - px(tabs, &["scroll_width"]);
                assert!(
                    !overflows(tabs) && spare >= TAB_FIT_MARGIN_PX,
                    "at 720 px the six tabs fit with {spare} px of {room} to spare ({state}): {out:#}"
                );
            }
            assert!(
                px(&out["focused"], &["tabs", "scroll_left"]) > 0.0,
                "focusing the last tab did not scroll the strip: {out:#}"
            );
            let first = &out["focused_first"]["tabs"];
            assert_eq!(
                (px(first, &["scroll_left"]), first["fades_start"].as_bool()),
                (0.0, Some(false)),
                "focusing the first tab left the strip scrolled: {out:#}"
            );
        }
        offsets.push((setup.name, out["clean"].clone()));
    }
    let defaults: Vec<&(&str, Value)> = offsets
        .iter()
        .filter(|(name, _)| DEFAULT_TEXT_SETUPS.iter().any(|s| s.name == *name))
        .collect();
    let (first_name, first) = defaults[0];
    for (name, clean) in &defaults[1..] {
        for control in CONTROLS {
            assert!(
                same_px(
                    px(clean, &[control, "right_offset"]),
                    px(first, &[control, "right_offset"])
                ),
                "the {control} sits apart at {name} and {first_name}"
            );
        }
    }
}

/// A window resized across 80em (1400 px to 1000 px wide) leaves the
/// controls in the tabs row, at the same right offset and top, and the row
/// as tall. Positive control: the first width is past 80em and the second
/// is not.
///
/// Mutation check: a listener that moves `#viewctl` under the bar on a
/// media query change below 80em, leaving the load-time place alone -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_a_resize_across_80em_leaves_the_view_controls_in_place() {
    let out = run_in_setup(
        &DEFAULT_TEXT,
        "layout-controls-resize",
        "now",
        LAYOUT_BUDGET_MS,
    );

    let (wide, narrow) = (&out["wide"], &out["narrow"]);
    assert_eq!(wide["wide"], true, "premise, past 80em: {out:#}");
    assert_eq!(narrow["wide"], false, "premise, under 80em: {out:#}");
    for seen in [wide, narrow] {
        assert_eq!(seen["parent"], "tabrow", "{out:#}");
    }
    assert!(
        same_px(px(wide, &["row_height"]), px(narrow, &["row_height"])),
        "{out:#}"
    );
    for control in CONTROLS {
        for key in ["right_offset", "top"] {
            assert!(
                same_px(px(wide, &[control, key]), px(narrow, &[control, key])),
                "the {control} {key} moved on the resize: {out:#}"
            );
        }
    }
}

/// The tabs row's spacing at 720 px and default text, where six tabs with
/// two-digit badges and the controls just fit: each tab's side padding
/// (`--sp-1`), the gap between tabs (`--sp-half`), the room from one label's
/// end to the next one's start (padding, gap, padding), and the controls'
/// left padding before the poll (`--sp-1`).
const TIGHT_TAB_PAD_PX: f64 = 4.0;
const TIGHT_TAB_GAP_PX: f64 = 2.0;
const TIGHT_LABEL_GAP_PX: f64 = TIGHT_TAB_PAD_PX + TIGHT_TAB_GAP_PX + TIGHT_TAB_PAD_PX;
const TIGHT_POLL_ROOM_PX: f64 = 4.0;

/// The tabs row's spacing before it was tightened to fit 720 px: tab side
/// padding (`--sp-3`) and the gap between tabs (`--sp-1`), and the room
/// between two labels they made.
const ROOMY_TAB_PAD_PX: f64 = 12.0;
const ROOMY_TAB_GAP_PX: f64 = 4.0;
const ROOMY_LABEL_GAP_PX: f64 = ROOMY_TAB_PAD_PX + ROOMY_TAB_GAP_PX + ROOMY_TAB_PAD_PX;

/// How much steeper than its even rise across the sweep one step of the
/// spacing may be: a continuous rise passes, a step at one width does not.
const SPACING_RATE_HEADROOM: f64 = 2.0;

/// Each control's right offset at default text: the row's right padding
/// (`--sp-4`), then the 5rem range button and slot with the controls' 8 px
/// gaps. The poll's offset follows Refresh's text width, so the sweep pins
/// it by its equality across widths.
const CONTROL_RIGHT_OFFSETS_PX: [(&str, f64); 3] =
    [("trigger", 16.0), ("slot", 104.0), ("refresh", 192.0)];

/// The tokens each of `CONTROL_RIGHT_OFFSETS_PX` is made of, named in a
/// failure so a deliberate token change points at its source.
const CONTROL_RIGHT_OFFSET_TOKENS: &str = "trigger: --sp-4; slot: the trigger's \
     offset + --col-range-trigger + --sp-2; refresh: the slot's offset + --col-range-slot + --sp-2";

/// The sweep's virtual-time budget. The whole sweep (the framed page's load,
/// its wait for two-digit badges, then 37 widths read 50 ms apart) ends
/// about 2.3 s into virtual time (`performance.now()` read where the
/// `layout-tab-spacing-sweep` scenario returns); the budget is set past the
/// driver's 30 s wait for the badges, so a page that never badges fails on
/// that wait's own message rather than on an exhausted budget.
const SPACING_SWEEP_BUDGET_MS: u64 = 40_000;

/// The numbers of a list in a reading.
fn numbers(reading: &Value, key: &str) -> Vec<f64> {
    reading[key]
        .as_array()
        .unwrap_or_else(|| panic!("no list at {key}: {reading:#}"))
        .iter()
        .flat_map(|v| v.as_array().cloned().unwrap_or_else(|| vec![v.clone()]))
        .map(|v| v.as_f64().expect("a number"))
        .collect()
}

/// The spacing values of one reading, by name: each tab's left and right
/// padding, the gap, one label gap per pair of neighboring tabs, and the
/// controls' left padding.
fn spacing_values(reading: &Value) -> Vec<(String, f64)> {
    let pads = numbers(reading, "tab_pad");
    let mut values: Vec<(String, f64)> = pads
        .iter()
        .enumerate()
        .map(|(i, v)| {
            (
                format!("tab {} {} padding", i / 2, ["left", "right"][i % 2]),
                *v,
            )
        })
        .collect();
    values.push(("tab gap".to_string(), px(reading, &["gap"])));
    for (i, gap) in numbers(reading, "label_gaps").into_iter().enumerate() {
        values.push((format!("label gap {i}"), gap));
    }
    values.push(("poll floor".to_string(), px(reading, &["poll_floor"])));
    values
}

/// One reading holds the tight spacing of 720 px: tab padding, gap, label
/// gaps and the poll's floor.
fn assert_tight_spacing(at: &str, reading: &Value) {
    for (name, value) in spacing_values(reading) {
        let want = match name.as_str() {
            "tab gap" => TIGHT_TAB_GAP_PX,
            "poll floor" => TIGHT_POLL_ROOM_PX,
            n if n.starts_with("label gap") => TIGHT_LABEL_GAP_PX,
            _ => TIGHT_TAB_PAD_PX,
        };
        assert!(
            same_px(value, want),
            "{at}: the {name} is {value} px, not {want}: {reading:#}"
        );
    }
}

/// The first tab's label starts at the view's content edge, and the six
/// tabs with their two-digit badges fit the strip with room to spare.
fn assert_edge_and_fit(at: &str, reading: &Value) {
    assert!(
        same_px(
            px(reading, &["first_label_left"]),
            px(reading, &["content_left"])
        ),
        "{at}: the first tab's label left the page's left edge: {reading:#}"
    );
    assert!(
        reading["badges"].as_array().is_some_and(|b| b
            .iter()
            .filter(|b| b.as_str().is_some_and(|t| t.len() == 2))
            .count()
            >= 2),
        "{at}: premise, two badges hold two digits: {reading:#}"
    );
    let spare = px(reading, &["strip_spare"]);
    assert!(
        reading["strip_overflows"] == false && spare >= TAB_FIT_MARGIN_PX,
        "{at}: the six tabs fit with {spare} px to spare: {reading:#}"
    );
}

/// Across a frame resized from 720 to 1440 px at default text in 20 px
/// steps, with two-digit badges: the tabs' side padding, the gap between
/// tabs, the room between neighboring labels and the controls' left padding
/// (the least room before the poll) are the tight values of `TIGHT_*` at
/// 720 px, where the room measured to the poll dot is that padding; at
/// 1440 px the labels sit at least `ROOMY_LABEL_GAP_PX` apart, as before the
/// row was tightened; no value falls as the width grows and no step between
/// two widths rises more than `SPACING_RATE_HEADROOM` times its even rise.
/// At every width the first tab's label starts at the view's content edge,
/// the six tabs fit with `TAB_FIT_MARGIN_PX` to spare, the controls keep one
/// top over the tabs row and one right offset (the range button, slot and
/// Refresh at `CONTROL_RIGHT_OFFSETS_PX`; the poll's by its equality across
/// widths), and the
/// poll room grows faster than the room between labels. Positive control:
/// the sweep read every width.
///
/// Mutation checks: the spacing set by a media query at 1100 px instead of
/// the clamp -> red (the step); the 720 px values kept at every width -> red
/// (1440 px is not roomy); the strip's left padding back to `--sp-5` less
/// `--sp-1` -> red (the first label off the edge); the poll room's floor
/// raised to `--sp-2` -> red (720 px); the poll room held at `--sp-1` ->
/// red (it grows no faster than the label gap); the controls' right padding
/// changed to `--sp-3` -> red (the right offsets) or `--sp-5` -> red (the
/// tabs no longer fit at 720 px).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_tab_spacing_grows_with_the_width_without_a_step() {
    let out = run_in_setup(
        &DEFAULT_TEXT,
        "layout-tab-spacing-sweep",
        "now",
        SPACING_SWEEP_BUDGET_MS,
    );

    assert_ran_in(&DEFAULT_TEXT, &out);
    let sweep = out["sweep"].as_array().expect("the sweep's readings");
    let widths: Vec<f64> = sweep.iter().map(|r| px(r, &["inner_width"])).collect();
    let want: Vec<f64> = (0..=36).map(|i| f64::from(720 + 20 * i)).collect();
    assert_eq!(widths, want, "premise, the sweep read every width: {out:#}");
    let (first, last) = (&sweep[0], &sweep[sweep.len() - 1]);

    assert_tight_spacing("720 px", first);
    for gap in numbers(last, "label_gaps") {
        assert!(
            gap >= ROOMY_LABEL_GAP_PX - LAYOUT_SLACK_PX,
            "1440 px: labels {gap} px apart, not roomy: {last:#}"
        );
    }

    let (rise_first, rise_last) = (spacing_values(first), spacing_values(last));
    let steps = (sweep.len() - 1) as f64;
    for pair in sweep.windows(2) {
        let at = format!(
            "{} -> {} px",
            pair[0]["inner_width"], pair[1]["inner_width"]
        );
        let (before, after) = (spacing_values(&pair[0]), spacing_values(&pair[1]));
        for (i, ((name, was), (_, now))) in before.iter().zip(&after).enumerate() {
            let even = (rise_last[i].1 - rise_first[i].1) / steps;
            assert!(
                *now >= was - LAYOUT_SLACK_PX,
                "{at}: the {name} fell from {was} to {now}: {out:#}"
            );
            assert!(
                now - was <= SPACING_RATE_HEADROOM.mul_add(even, LAYOUT_SLACK_PX),
                "{at}: the {name} jumped from {was} to {now} (even step {even}): {out:#}"
            );
        }
    }

    for reading in sweep {
        let at = format!("{} px", reading["inner_width"]);
        assert_edge_and_fit(&at, reading);
        let label_grew = numbers(reading, "label_gaps")[0] - numbers(first, "label_gaps")[0];
        let floor_grew = px(reading, &["poll_floor"]) - px(first, &["poll_floor"]);
        assert!(
            label_grew <= LAYOUT_SLACK_PX || floor_grew > label_grew,
            "{at}: the poll room grew no faster than the label gap: {reading:#}"
        );
        for control in CONTROLS {
            for key in ["right_offset", "top"] {
                assert!(
                    same_px(px(reading, &[control, key]), px(first, &[control, key])),
                    "{at}: the {control} {key} moved: {out:#}"
                );
            }
        }
        for (control, offset) in CONTROL_RIGHT_OFFSETS_PX {
            assert!(
                same_px(px(reading, &[control, "right_offset"]), offset),
                "{at}: the {control} sits {} px from the right, not {offset} \
                 ({CONTROL_RIGHT_OFFSET_TOKENS}): {reading:#}",
                px(reading, &[control, "right_offset"])
            );
        }
    }
    assert!(
        same_px(px(first, &["poll_room"]), TIGHT_POLL_ROOM_PX),
        "720 px: the room before the poll dot changed: {first:#}"
    );
}

/// At 1440 px with 200% text the window is 45em wide, as 720 px is at
/// default text, and the tabs are twice as wide: the tabs row keeps the
/// tight spacing of 720 px, the first label starts at the view's content
/// edge, and six tabs with two-digit badges fit with room to spare.
///
/// Mutation check: the spacing grown over the window's px width rather
/// than its rem width (`100vw - 720px`) -> red (the spacing at 200% text is
/// no longer the tight one).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_tab_spacing_at_double_text_keeps_the_narrow_fit() {
    let out = run_in_setup(&TEXT_200, "layout-tab-spacing", "now", LAYOUT_BUDGET_MS);

    assert_ran_in(&TEXT_200, &out);
    assert_tight_spacing(TEXT_200.name, &out);
    assert_edge_and_fit(TEXT_200.name, &out);
}

/// How far under its button the range popover opens: the page's `--sp-1`.
const POPOVER_GAP_PX: f64 = 4.0;

/// The range button opens the six ranges as a native popover just under it,
/// right edges aligned, with focus on the pressed range and aria-expanded
/// set; picking Week closes it, returns focus to the button, names Week on
/// it and puts the range in the address. A close without a pick returns
/// focus to the button, also when focus had already left the ranges for
/// the page (as a click on a bare spot leaves it). While it is open, a
/// verdict that grows the bar moves the button down and the ranges with
/// it. A step to a view without a window closes the ranges and puts focus
/// on that view's tab. Escape and a real click elsewhere need trusted
/// input this harness cannot send; the manual checklist covers them.
///
/// Mutation checks: drop the `closeRangePopover(true)` call from the range
/// buttons' click -> red (the picker stays open); drop the aria-expanded
/// write in onRangePopoverBeforeToggle -> red; drop placeRangePopover from
/// the beforetoggle handler -> red (the popover opens at the window's
/// corner); drop the close branch of onRangePopoverToggle -> red (focus
/// stays on the page after the bare close); drop the re-place in
/// trackTopbarHeight -> red (the ranges stay at their old top); focus the
/// button even when it is disabled -> red (focus stays on the page).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_the_range_button_opens_the_ranges_under_it_and_closes_on_a_pick() {
    let out = run_in_setup(
        &DEFAULT_TEXT,
        "layout-range-popover",
        "now",
        LAYOUT_BUDGET_MS,
    );

    assert_eq!(out["popover"], "", "{out:#}");
    assert_eq!(out["target"], "windowsel", "{out:#}");
    let closed = &out["closed"];
    assert_eq!(closed["open"], false, "{out:#}");
    assert_eq!(closed["expanded"], "false", "{out:#}");
    assert_eq!(closed["trigger_text"], "Today", "{out:#}");

    let opened = &out["opened"];
    assert_eq!(opened["open"], true, "{out:#}");
    assert_eq!(opened["expanded"], "true", "{out:#}");
    assert_eq!(opened["focused"], "today", "{out:#}");
    assert_under_the_button(opened, &out);

    let picked = &out["picked"];
    assert_eq!(picked["open"], false, "{out:#}");
    assert_eq!(picked["expanded"], "false", "{out:#}");
    assert_eq!(picked["focused"], "range-trigger", "{out:#}");
    assert_eq!(picked["trigger_text"], "Week", "{out:#}");
    assert_eq!(picked["hash"], "#now?range=week", "{out:#}");

    assert_eq!(out["reopened"]["focused"], "week", "{out:#}");
    for state in ["dismissed", "bare_dismissed"] {
        let seen = &out[state];
        assert_eq!(seen["open"], false, "{state}: {out:#}");
        assert_eq!(seen["expanded"], "false", "{state}: {out:#}");
        assert_eq!(seen["focused"], "range-trigger", "{state}: {out:#}");
    }
    assert_eq!(
        out["blurred_to"], "body",
        "premise, focus left the ranges for the page before the bare close: {out:#}"
    );

    let (before, grown) = (&out["before_grow"], &out["grown"]);
    assert_eq!(grown["open"], true, "{out:#}");
    assert!(
        px(grown, &["trigger_top"]) > px(before, &["trigger_top"]),
        "premise, the grown verdict moved the button down: {out:#}"
    );
    assert_under_the_button(grown, &out);

    let windowless = &out["windowless"];
    assert_eq!(windowless["open"], false, "{out:#}");
    assert_eq!(windowless["expanded"], "false", "{out:#}");
    assert_eq!(windowless["focused"], "tab-models", "{out:#}");
}

/// The open ranges sit `POPOVER_GAP_PX` under the button, right edges aligned.
fn assert_under_the_button(seen: &Value, out: &Value) {
    let below = px(seen, &["below"]);
    assert!(
        same_px(below, POPOVER_GAP_PX),
        "the ranges open {below} px from the button: {out:#}"
    );
    assert!(same_px(px(seen, &["right_gap"]), 0.0), "{out:#}");
}

/// The most layout shift a view's first load may add up to (the "good"
/// cumulative layout shift threshold).
const LOAD_SHIFT_LIMIT: f64 = 0.1;

/// One layout scenario on the dense case, whose verdict is as long as a
/// busy day's, in the setup's window and text size.
fn dense_in_setup(setup: &Setup, name: &'static str, hash: &'static str) -> Value {
    use crate::handlers::status::panel_fixtures::FIXTURE_NOW_MS;
    use crate::handlers::status::ui_case_fixtures::{CaseSource, UiCase};
    let window = format!("--window-size={},900", setup.width);
    let preferences = json!({ "webkit": { "webprefs": { "default_font_size": setup.font_px } } });
    browser::run_case_scenario_in_profile(
        &browser::Scenario {
            name,
            hash,
            snippets: &[LAYOUT_DRIVER],
            budget_ms: LAYOUT_BUDGET_MS,
        },
        browser::CaseServed {
            source: CaseSource::open(UiCase::Dense, FIXTURE_NOW_MS, "127.0.0.1:8787"),
            now_ms: Some(FIXTURE_NOW_MS),
        },
        &[&window],
        &preferences,
    )
    .result
}

/// The views a first load is measured on in each setup: all six at every
/// width the page supports and at 200% text.
const LOAD_SHIFT_SETUPS: [&Setup; 4] = [&FLOOR, &MIDDLE, &DEFAULT_TEXT, &TEXT_200];

/// The setups where the dense case's long verdict takes two lines and the
/// start-up verdict one.
const WRAPPING_VERDICT_SETUPS: [&Setup; 2] = [&FLOOR, &TEXT_200];

/// Loading each of the six views of the dense case at 720, 1024 and
/// 1440 px and at 1440 px with 200% text, the view's first section starts
/// where it settles, and every layout shift from the start-up state until
/// two refreshes after the view settled sums to under 0.1, whatever it
/// moves, including the dense case's long verdict replacing the one-line
/// start-up verdict. The score is computed from the page's geometry after
/// each change (the driver's pageShiftScorer), so it does not depend on
/// which changes the browser happened to give a frame of their own.
/// Positive controls: the start-up verdict was up when the held first
/// answer landed, and at 720 px and 200% text it read on one line and the
/// dense verdict on two.
///
/// Mutation checks: move the range picker, Refresh and the poll indicator
/// back into the verdict line (a load handler appending `#viewctl` to
/// `#verdict`) -> red (Now at 720 px starts at 202 px and settles at
/// 239 px); hold nothing in modelsSection (no `modelsHeldList` return and
/// the list drawn unheld), so the whole list draws before the seven-day
/// read answers -> red on Models at 720 px (0.49: the read moves the unused
/// models after the first paint); drop
/// the two-line `min-height` on `.verdict-lead` -> red at 720 px (the view
/// starts at 166 px and settles at 187 px); drop the hidden return in
/// viewSection for a section awaiting its first answer under another such
/// section -> red (0.24 on Now at 720 px: the attention answer pushes the
/// loading cards under it down); draw the pane's Loading line for a loading
/// source -> red (the view starts at 237 px and settles at 187 px).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_a_first_load_shifts_the_layout_under_the_limit_on_every_view() {
    for setup in LOAD_SHIFT_SETUPS {
        let wraps = WRAPPING_VERDICT_SETUPS
            .iter()
            .any(|wrapping| wrapping.name == setup.name);
        for (view, _) in VIEWS {
            let out = dense_in_setup(setup, "layout-shift-on-load", view);

            let at = format!("{view} at {}", setup.name);
            assert_ran_in(setup, &out);
            assert_eq!(out["view"], *view, "{at}");
            assert_eq!(
                out["start_up"]["text"], "Checking routing state",
                "{at}: premise, the start-up verdict was up first: {out:#}"
            );
            if wraps {
                assert_eq!(
                    out["start_up"]["verdict_lines"], 1,
                    "{at}: premise, the start-up verdict is one line: {out:#}"
                );
                assert!(
                    px(&out, &["settled", "verdict_lines"]) >= 2.0,
                    "{at}: premise, the dense verdict wraps: {out:#}"
                );
            }
            let start_top = px(&out, &["view_top", "start_up"]);
            let settled_top = px(&out, &["view_top", "settled"]);
            assert!(
                (start_top - settled_top).abs() <= LAYOUT_SLACK_PX,
                "{at}: the view starts at {start_top} px and settles at {settled_top} px: {out:#}"
            );
            let sum = px(&out, &["sum"]);
            eprintln!("{at}: layout shift {sum:.4}");
            assert!(sum < LOAD_SHIFT_LIMIT, "{at}: layout shift {sum}: {out:#}");
        }
    }
}

/// The first-load scorer counts an element that starts below the fold and
/// moves into view: a probe under a block twice the viewport's height
/// rises into view when the block goes. Positive control: the probe did
/// start below the fold and end inside it.
///
/// Mutation check: skip an element in pageShiftScorer whenever its old box
/// is outside the viewport -> red (the move scores 0).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_the_shift_scorer_counts_a_move_into_view() {
    let out = dense_in_setup(&MIDDLE, "layout-shift-scorer-into-view", "now");

    let viewport = px(&out, &["viewport_h"]);
    assert!(
        px(&out, &["probe_top", "before"]) >= viewport,
        "premise, the probe starts below the fold: {out:#}"
    );
    assert!(
        px(&out, &["probe_top", "after"]) < viewport,
        "premise, the probe ends in view: {out:#}"
    );
    assert!(
        px(&out, &["sum"]) > 0.0,
        "the move into view scored 0: {out:#}"
    );
}

/// At 1024 px, the first head of Config, of the Doctor report and of Now's
/// Providers on an empty ledger has the same text and top over the card the
/// host draws in its place as over the answered section: the loading card
/// for Config and Providers, the failure card for the Doctor report (whose
/// loading card is never drawn, as it waits under the attention section).
/// Positive control: each card reading was taken over that card.
///
/// Mutation checks: drop the head above the Config source strip
/// (sourceSection) -> red (the answered Config has no head); drop the head
/// above the Doctor report -> red; draw Now's empty card without its
/// Providers head (providersEmpty) -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_a_section_head_holds_still_from_loading_to_answered() {
    use crate::handlers::status::panel_fixtures::FIXTURE_NOW_MS;
    use crate::handlers::status::ui_case_fixtures::{CaseSource, UiCase};
    for (view, case) in [
        ("config", UiCase::Dense),
        ("doctor", UiCase::Dense),
        ("now", UiCase::Empty),
    ] {
        let window = format!("--window-size={},900", MIDDLE.width);
        let preferences =
            json!({ "webkit": { "webprefs": { "default_font_size": MIDDLE.font_px } } });
        let out = browser::run_case_scenario_in_profile(
            &browser::Scenario {
                name: "layout-head-across-load",
                hash: view,
                snippets: &[LAYOUT_DRIVER],
                budget_ms: LAYOUT_BUDGET_MS,
            },
            browser::CaseServed {
                source: CaseSource::open(case, FIXTURE_NOW_MS, "127.0.0.1:8787"),
                now_ms: Some(FIXTURE_NOW_MS),
            },
            &[&window],
            &preferences,
        )
        .result;
        let card = if view == "doctor" {
            "unavailable-msg"
        } else {
            "skeleton"
        };
        assert_eq!(out["card_kind"], card, "{view}: positive control: {out:#}");
        assert!(
            out["card"].is_object(),
            "{view}: no head over the card: {out:#}"
        );
        assert!(
            out["answered"].is_object(),
            "{view}: the answered section has no head: {out:#}"
        );
        assert_eq!(
            out["answered"]["text"], out["card"]["text"],
            "{view}: {out:#}"
        );
        assert!(
            (px(&out, &["answered", "top"]) - px(&out, &["card", "top"])).abs() <= LAYOUT_SLACK_PX,
            "{view}: the head moved: {out:#}"
        );
    }
}

/// The setups where the verdict wraps, so a view without its link could
/// lose a line.
const TAB_ROW_SETUPS: [&Setup; 2] = [&FLOOR, &TEXT_200];

/// At 720 px and at 1440 px with 200% text, clicking the Models tab under
/// a verdict that links to Models leaves the tabs row where it was: the
/// link ends the sentence's last line rather than taking a line of its
/// own. Positive controls: Now shows the link and Models drops it.
///
/// Mutation check: give `.verdict-link` `display: block` (the link on a
/// line of its own) -> red (the tabs row rises on Models).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_the_tabs_row_holds_still_when_the_verdict_link_drops() {
    for setup in TAB_ROW_SETUPS {
        let out = run_in_setup(
            setup,
            "layout-tabs-across-switch",
            "now",
            VERDICT_OUTAGE_BUDGET_MS,
        );

        let at = setup.name;
        assert_ran_in(setup, &out);
        assert!(
            px(&out, &["now", "verdict_lines"]) >= 2.0,
            "{at}: premise, the verdict wraps: {out:#}"
        );
        assert_eq!(out["now"]["link"], "See Models", "{at}: {out:#}");
        assert_eq!(out["models"]["link"], "", "{at}: {out:#}");
        assert!(
            (px(&out, &["now", "tabs_top"]) - px(&out, &["models", "tabs_top"])).abs()
                <= LAYOUT_SLACK_PX,
            "{at}: the tabs row moved: {out:#}"
        );
    }
}

/// A script that runs before the page's own, so the page starts in a browser
/// shaped the way the row needs.
fn with_script_before_the_page(page: String, script: &str) -> String {
    const OPENS_BODY: &str = "<body>\n";
    assert_eq!(
        page.matches(OPENS_BODY).count(),
        1,
        "the page opens one body"
    );
    page.replacen(
        OPENS_BODY,
        &format!("{OPENS_BODY}<script>{script}</script>\n"),
        1,
    )
}

/// A ResizeObserver that hands its callback entries reshaped by `reshape`
/// (a JS expression over `e`, the real entry), counting each one.
fn reshaped_observer(reshape: &str) -> String {
    format!(
        "(function () {{ var Real = window.ResizeObserver; window.routectlReshapedEntries = 0; \
         window.ResizeObserver = function (cb) {{ return new Real(function (entries, o) {{ \
         cb(entries.map(function (e) {{ window.routectlReshapedEntries++; return {reshape}; }}), o); \
         }}); }}; }})();"
    )
}

/// One way a browser can differ from the one the page is built against.
struct ObserverRow {
    name: &'static str,
    script: String,
    scenario: &'static str,
    observer: &'static str,
    reshaped: bool,
}

fn observer_rows() -> Vec<ObserverRow> {
    vec![
        ObserverRow {
            name: "no ResizeObserver",
            script: "delete window.ResizeObserver;".to_owned(),
            scenario: "layout-topbar-padding-resized",
            observer: "undefined",
            reshaped: false,
        },
        ObserverRow {
            name: "one border box, not a list",
            script: reshaped_observer(
                "{ target: e.target, contentRect: e.contentRect, borderBoxSize: e.borderBoxSize[0] }",
            ),
            scenario: "layout-topbar-padding",
            observer: "function",
            reshaped: true,
        },
        ObserverRow {
            name: "no border box",
            script: reshaped_observer("{ target: e.target, contentRect: e.contentRect }"),
            scenario: "layout-topbar-padding",
            observer: "function",
            reshaped: true,
        },
    ]
}

/// In a browser with no ResizeObserver, or one whose entries carry the
/// border box as a single size or not at all, the page still starts (its
/// first verdict lands and a tab click opens its view), and the page's
/// scroll-padding-top is the bar's height as drawn both at first and after
/// a long verdict makes the bar taller (with no observer, once the window
/// reports a resize). Positive controls: the row's browser shape took hold
/// (the observer is gone, or the page's observer was handed reshaped
/// entries), and the long verdict did grow the bar.
///
/// Mutation checks: construct the observer without the feature check in
/// trackTopbarHeight -> red (no observer: the page never starts); drop the
/// resize listener -> red (no observer: the padding stays at the first
/// height); read `entries[0].borderBoxSize[0].blockSize` unguarded -> red
/// (both reshaped rows: the padding stays at the first height).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_the_bar_height_feeds_scroll_padding_without_the_usual_observer() {
    let setup = &DEFAULT_TEXT;
    for row in observer_rows() {
        let scenario = browser::Scenario {
            name: row.scenario,
            hash: "now",
            snippets: &[LAYOUT_DRIVER],
            budget_ms: VERDICT_OUTAGE_BUDGET_MS,
        };
        let window = format!("--window-size={},900", setup.width);
        let preferences =
            json!({ "webkit": { "webprefs": { "default_font_size": setup.font_px } } });
        let out = browser::run_scenario_on_patched_page_in_profile(
            &scenario,
            |page| with_script_before_the_page(page, &row.script),
            &[&window],
            &preferences,
        )
        .result;

        let at = row.name;
        assert_ran_in(setup, &out);
        assert_eq!(out["observer"], row.observer, "{at}: premise: {out:#}");
        assert_eq!(
            out["reshaped_entries"].as_u64().unwrap_or(0) > 0,
            row.reshaped,
            "{at}: premise: {out:#}"
        );
        assert_eq!(
            out["tabs_answer"], true,
            "{at}: the tabs did not start: {out:#}"
        );
        for reading in ["first", "wrapped"] {
            let height = px(&out, &[reading, "bar_height"]);
            let padding = px(&out, &[reading, "scroll_padding"]);
            assert!(
                (height - padding).abs() <= LAYOUT_SLACK_PX,
                "{at}, {reading} verdict: padding {padding} for a {height} px bar: {out:#}"
            );
        }
        assert!(
            px(&out, &["wrapped", "bar_height"]) > px(&out, &["first", "bar_height"]),
            "{at}: premise, the bar grew: {out:#}"
        );
    }
}

fn run_config_path(name: &'static str, width: u32) -> Value {
    let scenario = browser::Scenario {
        name,
        hash: "config",
        snippets: &[LAYOUT_DRIVER],
        budget_ms: LAYOUT_BUDGET_MS,
    };
    let window = format!("--window-size={width},900");
    browser::run_scenario_with(&scenario, &[&window]).result
}

/// A config path longer than its row, at 720, 1024 and 1440 px, once with
/// slashes and once as a Windows path with backslashes: it sits on a strip
/// row of its own, moves to a new line only right after a separator, is cut
/// nowhere (no overflow, nothing past the strip, the page does not scroll
/// sideways), carries no title, and both its text and a selection of it are
/// the served path exactly. Positive control: the path does wrap at every
/// width, so the separator rule was exercised.
///
/// Mutation checks: drop `display: inline-block` from `.cfgpath-piece` ->
/// red (a line breaks inside a segment); drop `grid-column` from
/// `.cfgfact--path` -> red (the path shares its row); stop `pathPieces`
/// ending a piece at a backslash -> red (the Windows path breaks inside a
/// segment).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_config_path_wraps_only_after_a_separator_and_is_never_cut() {
    let shapes = [
        ("slashes", "layout-config-path", "/|"),
        ("backslashes", "layout-config-path-windows", "\\|"),
    ];
    for (shape, scenario, after_separator) in shapes {
        for width in [720, 1024, 1440] {
            let out = run_config_path(scenario, width);
            let at = format!("{shape} at {width} px");
            assert_eq!(out["inner_width"].as_u64(), Some(u64::from(width)), "{at}");
            assert_eq!(out["text"], out["wire"], "{at}: {out:#}");
            assert_eq!(out["selected"], out["wire"], "{at}: {out:#}");
            assert_eq!(out["title"], Value::Null, "{at}: {out:#}");
            assert!(
                out["lines"].as_u64().unwrap_or(0) > 1,
                "{at}: premise, the path wraps: {out:#}"
            );
            let inside_segment: Vec<&Value> = list(&out, "breaks")
                .iter()
                .filter(|b| !b.as_str().is_some_and(|b| b.starts_with(after_separator)))
                .collect();
            assert_eq!(inside_segment, Vec::<&Value>::new(), "{at}: {out:#}");
            assert_eq!(out["cut"], false, "{at}: {out:#}");
            assert_eq!(out["right_inside_strip"], true, "{at}: {out:#}");
            assert_eq!(out["row_to_itself"], true, "{at}: {out:#}");
            assert_eq!(out["page_scrolls_sideways"], false, "{at}: {out:#}");
        }
    }
}

/// The line that declares the page's path splitter.
const PATH_PIECES_DECLARED: &str = "  function pathPieces(path) {\n";

/// Each config path shape, with the pieces the strip draws it in: a piece
/// ends at the first slash or backslash after a named segment, and the rest
/// of a run of separators (the root's included) starts the next piece.
const PATH_PIECE_ROWS: &[(&str, &str, &[&str])] = &[
    ("posix path", "/a/b/c.toml", &["/a/", "b/", "c.toml"]),
    ("separator runs", "//x//y/z", &["//x/", "/y/", "z"]),
    (
        "relative path",
        "relative/dir/f",
        &["relative/", "dir/", "f"],
    ),
    ("root alone", "/", &["/"]),
    (
        "windows path",
        "C:\\Users\\op\\config.toml",
        &["C:\\", "Users\\", "op\\", "config.toml"],
    ),
    (
        "windows share",
        "\\\\host\\share\\config.toml",
        &["\\\\host\\", "share\\", "config.toml"],
    ),
    (
        "mixed separators",
        "C:\\Users/op\\rc/config.toml",
        &["C:\\", "Users/", "op\\", "rc/", "config.toml"],
    ),
    ("trailing slash", "/etc/routectl/", &["/etc/", "routectl/"]),
    ("trailing backslash", "C:\\cfg\\", &["C:\\", "cfg\\"]),
    ("empty", "", &[]),
];

/// The page with its path splitter and the rows' paths published on
/// `window`, for the driver to call.
fn with_published_path_pieces(page: String) -> String {
    assert_eq!(
        page.matches(PATH_PIECES_DECLARED).count(),
        1,
        "the page declares its path splitter as this test expects"
    );
    let inputs: Vec<&str> = PATH_PIECE_ROWS.iter().map(|(_, path, _)| *path).collect();
    let inputs = serde_json::to_string(&inputs).expect("the paths as JSON");
    page.replace(
        PATH_PIECES_DECLARED,
        &format!(
            "  window.routectlPathPieces = pathPieces;\n  \
             window.routectlPathPieceInputs = {inputs};\n{PATH_PIECES_DECLARED}"
        ),
    )
}

/// The page cuts every row's path into the pieces listed, and the pieces
/// put back together are the path exactly, so a copy of the drawn path is
/// the served one.
///
/// Mutation check: stop `pathPieces` ending a piece at a backslash -> red
/// (the Windows rows come back as one piece).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_config_path_pieces_end_after_each_separator_and_rejoin_exactly() {
    let scenario = browser::Scenario {
        name: "layout-config-path-pieces",
        hash: "config",
        snippets: &[LAYOUT_DRIVER],
        budget_ms: LAYOUT_BUDGET_MS,
    };
    let out = browser::run_scenario_on_patched_page(&scenario, with_published_path_pieces).result;
    let drawn = out.as_array().expect("one list of pieces per path");
    assert_eq!(drawn.len(), PATH_PIECE_ROWS.len(), "{out:#}");
    for ((row, path, pieces), got) in PATH_PIECE_ROWS.iter().zip(drawn) {
        assert_eq!(*got, json!(pieces), "row `{row}`");
        let rejoined: String = got
            .as_array()
            .expect("a list of pieces")
            .iter()
            .map(|p| p.as_str().expect("a piece"))
            .collect();
        assert_eq!(rejoined, *path, "row `{row}`");
    }
}

/// The audit is not blind: over planted boxes beside the view it flags a
/// numeral cut by an ellipsis, one clipped without, one pushed past the
/// window's edge, a scroller the keyboard cannot reach (once as a bare box,
/// once as a table scroller with no focus of its own), and two labels drawn
/// over each other; it lets through the same scroller made focusable, files a
/// titled name apart from the text it hides, and reads the planted table
/// scroller as unnamed and unfocusable.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_layout_audit_flags_planted_cut_offs_and_collisions() {
    let out = run_layout(&TEXT_200, "traffic?range=week&group=alias");
    let ctl = &out["controls"];
    let hidden: Vec<(&str, &str)> = list(ctl, "hidden")
        .iter()
        .map(|h| {
            (
                h["kind"].as_str().expect("a kind"),
                h["el"].as_str().expect("an element"),
            )
        })
        .collect();

    let flagged = |kind: &str, id_text: &str| {
        hidden
            .iter()
            .any(|(k, el)| *k == kind && el.contains(id_text))
    };
    assert!(flagged("ellipsis", "123456789012345"), "{ctl:#}");
    assert!(flagged("clipped", "987654321098765"), "{ctl:#}");
    assert!(flagged("offscreen", "555555555555"), "{ctl:#}");
    assert!(
        flagged("unreachable-scroller", "routectl-planted-table-cell"),
        "{ctl:#}"
    );
    assert_eq!(
        hidden
            .iter()
            .filter(|(k, _)| *k == "unreachable-scroller")
            .count(),
        2,
        "only the unfocusable scrollers are flagged: {ctl:#}"
    );
    assert_eq!(hidden.len(), 5, "{ctl:#}");
    let planted = list(ctl, "table_scrollers");
    assert_eq!(planted.len(), 1, "{ctl:#}");
    assert_eq!(planted[0]["name"], "", "{ctl:#}");
    assert_eq!(planted[0]["self_focusable"], false, "{ctl:#}");
    assert_eq!(planted[0]["caption"], "Planted table", "{ctl:#}");
    assert_eq!(list(ctl, "titled_names").len(), 1, "{ctl:#}");
    assert_eq!(list(ctl, "collisions").len(), 1, "{ctl:#}");
}

/// Every window's reset, at its longest (weekday, date, time and span), sits
/// on its own line under its bar (its top at or below the bar's bottom, its
/// left edge at the bar's) and never over it, inside its card and in full,
/// and the bar stays inside the card beside it, on
/// Now and on Accounts, at the 720 px floor and at 200% text, and the page
/// does not scroll sideways. Positive controls: the page ran at the setup's
/// size, resets were measured, and a reset planted over a bar is reported.
///
/// Mutation checks: give `.meter-bar` `min-width: 40rem` -> red (the bar
/// runs past its card at 200% text); put `.meter-reset` in `grid-column: 3`
/// with `grid-row: 1` -> red (`below_bar`, the reset beside the figure).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_a_window_reset_sits_under_its_bar() {
    for setup in [&FLOOR, &TEXT_200] {
        for view in ["now", "accounts"] {
            let out = run_in_setup(setup, "layout-resets", view, LAYOUT_BUDGET_MS);
            let at = format!("{view} at {}", setup.name);
            assert_eq!(
                out["root_font_px"].as_f64(),
                Some(f64::from(setup.font_px)),
                "{at}: {out:#}"
            );
            assert_eq!(
                out["inner_width"].as_u64(),
                Some(u64::from(setup.width)),
                "{at}"
            );
            assert_eq!(out["page_scrolls_sideways"], false, "{at}: {out:#}");
            assert_eq!(out["planted_overlap_seen"], true, "{at}: {out:#}");
            let fits = list(&out, "fits");
            assert!(!fits.is_empty(), "{at}: no reset measured: {out:#}");
            for fit in fits {
                assert!(
                    fit["text"].as_str().unwrap_or("").contains("Nov"),
                    "{at}: not the dated form: {fit:#}"
                );
                assert_eq!(fit["overlaps_bar"], false, "{at}: {fit:#}");
                assert_eq!(fit["below_bar"], true, "{at}: {fit:#}");
                assert_eq!(fit["starts_under_bar"], true, "{at}: {fit:#}");
                assert_eq!(fit["inside_card"], true, "{at}: {fit:#}");
                assert_eq!(fit["bar_inside_card"], true, "{at}: {fit:#}");
                assert_eq!(fit["hidden"], Value::Null, "{at}: {fit:#}");
                assert!(
                    fit["bar_width"].as_u64().unwrap_or(0) > 0,
                    "{at}: the bar collapsed: {fit:#}"
                );
            }
        }
    }
}

const CASES_DRIVER: &str = include_str!("page_browser_cases_driver.js");

/// The widths and text sizes a bar's end is measured at.
const EDGE_SETUPS: &[Setup] = &[
    FLOOR,
    Setup {
        name: "1024 px, default text",
        width: 1024,
        font_px: 16,
    },
    DEFAULT_TEXT,
    TEXT_200,
];

/// Chrome switches that pin the page's color scheme, with whether it is dark.
const EDGE_THEMES: &[(&str, bool)] = &[
    ("--blink-settings=preferredColorScheme=0", true),
    ("--blink-settings=preferredColorScheme=1", false),
];

/// The Now glance of the five-seat pool, whose one card holds four meters
/// with figures of one and two digits, measured in `setup` and `theme`.
fn now_bar_edges(setup: &Setup, theme: &str) -> Value {
    use crate::handlers::status::panel_fixtures::FIXTURE_NOW_MS;
    use crate::handlers::status::ui_case_fixtures::{CaseSource, UiCase};
    let window = format!("--window-size={},900", setup.width);
    let preferences = json!({ "webkit": { "webprefs": { "default_font_size": setup.font_px } } });
    browser::run_case_scenario_in_profile(
        &browser::Scenario {
            name: "case-now-bar-edges",
            hash: "now",
            snippets: &[CASES_DRIVER],
            budget_ms: LAYOUT_BUDGET_MS,
        },
        browser::CaseServed {
            source: CaseSource::open(UiCase::FiveSeatPool, FIXTURE_NOW_MS, "127.0.0.1:8787"),
            now_ms: Some(FIXTURE_NOW_MS),
        },
        &[&window, theme],
        &preferences,
    )
    .result
}

/// The dense case's Accounts view measured in `setup` and `theme`: each
/// window column of every pool table.
fn accounts_column_edges(setup: &Setup, theme: &str) -> Value {
    use crate::handlers::status::panel_fixtures::FIXTURE_NOW_MS;
    use crate::handlers::status::ui_case_fixtures::{CaseSource, UiCase};
    let window = format!("--window-size={},900", setup.width);
    let preferences = json!({ "webkit": { "webprefs": { "default_font_size": setup.font_px } } });
    browser::run_case_scenario_in_profile(
        &browser::Scenario {
            name: "case-accounts-columns",
            hash: "accounts",
            snippets: &[CASES_DRIVER],
            budget_ms: LAYOUT_BUDGET_MS,
        },
        browser::CaseServed {
            source: CaseSource::open(UiCase::Dense, FIXTURE_NOW_MS, "127.0.0.1:8787"),
            now_ms: Some(FIXTURE_NOW_MS),
        },
        &[&window, theme],
        &preferences,
    )
    .result
}

fn edge(meter: &Value, key: &str) -> f64 {
    meter[key]
        .as_f64()
        .unwrap_or_else(|| panic!("no {key}: {meter:#}"))
}

/// The meters of the one card in `out` holding the most of them, checked to
/// end at one bar edge and one figure column; returns how many it held.
fn assert_one_edge_per_card(at: &str, out: &Value, setup: &Setup, is_dark: bool) -> usize {
    assert_eq!(
        out["root_font_px"].as_f64(),
        Some(f64::from(setup.font_px)),
        "{at}: the profile's font size did not apply"
    );
    assert_eq!(
        out["inner_width"].as_u64(),
        Some(u64::from(setup.width)),
        "{at}"
    );
    assert_eq!(out["dark"], is_dark, "{at}: the theme did not apply");
    assert_eq!(out["page_scrolls_sideways"], false, "{at}: {out:#}");
    let cards = list(out, "cards");
    let busiest = cards
        .iter()
        .max_by_key(|c| list(c, "meters").len())
        .unwrap_or_else(|| panic!("{at}: no card measured: {out:#}"));
    let meters = list(busiest, "meters");
    let widths: Vec<f64> = meters.iter().map(|m| edge(m, "pct_text_width")).collect();
    assert!(
        widths.iter().any(|w| (w - widths[0]).abs() > 1.0),
        "{at}: the figures are all one width, so a column sized per meter would pass: {busiest:#}"
    );
    for key in ["bar_right", "pct_left", "pct_right", "bar_left"] {
        for m in meters {
            assert!(
                (edge(m, key) - edge(&meters[0], key)).abs() <= 0.5,
                "{at}: `{key}` differs between meters of one card: {busiest:#}"
            );
        }
    }
    for m in meters {
        assert!(edge(m, "bar_right") < edge(m, "pct_left"), "{at}: {m:#}");
        assert!(
            edge(m, "bar_right") - edge(m, "bar_left") > 0.0,
            "{at}: {m:#}"
        );
    }
    meters.len()
}

/// Every bar in a Now pool card ends at the same x, with its used figure
/// in one fixed column after it (the five-seat pool's card: four meters,
/// figures `42%`, `95%`, `10%`, `0%`), at 720, 1024 and 1440 px and at
/// 1440 px with 200% text, dark and light. Positive controls: the setup's
/// width, text size and theme applied, the card measured holds meters whose
/// figures differ in drawn width, and it holds four meters.
///
/// Mutation check: give the calm meters their own auto-width figure column
/// with `.meter--calm { grid-template-columns: minmax(0, max-content)
/// minmax(4rem, 1fr) auto; column-gap: var(--sp-2); }` -> red (`bar_right`
/// differs: each calm meter sizes its own figure column).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_now_every_bar_in_a_pool_card_ends_at_one_edge() {
    for setup in EDGE_SETUPS {
        for (theme, is_dark) in EDGE_THEMES {
            let at = format!("Now at {} (dark: {is_dark})", setup.name);
            let now = now_bar_edges(setup, theme);
            assert_eq!(
                assert_one_edge_per_card(&at, &now, setup, *is_dark),
                4,
                "{at}: {now:#}"
            );
        }
    }
}

/// In every Accounts pool table each window column's bars start and end at
/// one x (+-0.5 px) and their used figures share one column after the
/// bars, on the dense case (pool `seats`: five seats, a 5 h and a 7 day
/// window each, figures of one, two and three digits; pool `standby`: one
/// seat; beside them the windowless entries not in a pool) at 720, 1024
/// and 1440 px and at
/// 1440 px with 200% text, dark and light; the page never scrolls sideways
/// and each pool is one card around one table, with no card per seat.
/// Positive controls: the setup applied, the `seats` table holds two window
/// columns of five bars each, and the figures in a column differ in width
/// (so a column sized per bar would show).
///
/// Mutation check: give each cell's meter its figure column at
/// `max-content` (`--meter-cols-cell: minmax(4rem, 1fr) max-content`) ->
/// red (the `100%` bar ends left of the others in its column).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_accounts_every_bar_in_a_pool_starts_and_ends_at_one_x() {
    for setup in EDGE_SETUPS {
        for (theme, is_dark) in EDGE_THEMES {
            let at = format!("Accounts at {} (dark: {is_dark})", setup.name);
            let out = accounts_column_edges(setup, theme);
            assert_eq!(
                out["root_font_px"].as_f64(),
                Some(f64::from(setup.font_px)),
                "{at}: the profile's font size did not apply"
            );
            assert_eq!(
                out["inner_width"].as_u64(),
                Some(u64::from(setup.width)),
                "{at}"
            );
            assert_eq!(out["dark"], *is_dark, "{at}: the theme did not apply");
            assert_eq!(out["page_scrolls_sideways"], false, "{at}: {out:#}");
            assert_eq!(out["seat_cards"], 0, "{at}: {out:#}");
            let tables = list(&out, "tables");
            let ids: Vec<&Value> = tables.iter().map(|t| &t["id"]).collect();
            assert_eq!(
                ids,
                [
                    &json!("accounts-pool-kseats-table"),
                    &json!("accounts-pool-kstandby-table"),
                    &json!("accounts-nopool-table")
                ],
                "{at}: {out:#}"
            );
            for table in tables {
                assert_eq!(table["card"], true, "{at}: {table:#}");
                let columns = list(table, "columns");
                if table["id"] == "accounts-nopool-table" {
                    assert!(columns.is_empty(), "{at}: {table:#}");
                    continue;
                }
                if table["id"] == "accounts-pool-kstandby-table" {
                    assert_eq!(columns.len(), 2, "{at}: {table:#}");
                    continue;
                }
                assert_eq!(columns.len(), 2, "{at}: {table:#}");
                let widths: Vec<usize> = list(&columns[0], "bars")
                    .iter()
                    .map(|b| b["pct"].as_str().map_or(0, str::len))
                    .collect();
                assert!(
                    widths.iter().any(|w| *w != widths[0]),
                    "{at}: the figures are one width, so a per-bar column would pass: {table:#}"
                );
                for column in columns {
                    let bars = list(column, "bars");
                    assert_eq!(bars.len(), 5, "{at}: {column:#}");
                    for key in ["left", "right", "pct_left", "pct_right"] {
                        for bar in bars {
                            assert!(
                                (edge(bar, key) - edge(&bars[0], key)).abs() <= 0.5,
                                "{at}: `{key}` differs in one column: {column:#}"
                            );
                        }
                    }
                    for bar in bars {
                        assert!(edge(bar, "right") < edge(bar, "pct_left"), "{at}: {bar:#}");
                        assert!(
                            edge(bar, "right") - edge(bar, "left") > 0.0,
                            "{at}: {bar:#}"
                        );
                    }
                }
            }
        }
    }
}

/// `case`'s Accounts view measured in `setup`: each table's window heads,
/// bars and account names.
fn accounts_template(
    setup: &Setup,
    case: crate::handlers::status::ui_case_fixtures::UiCase,
) -> Value {
    use crate::handlers::status::panel_fixtures::FIXTURE_NOW_MS;
    use crate::handlers::status::ui_case_fixtures::CaseSource;
    let window = format!("--window-size={},900", setup.width);
    let preferences = json!({ "webkit": { "webprefs": { "default_font_size": setup.font_px } } });
    browser::run_case_scenario_in_profile(
        &browser::Scenario {
            name: "case-accounts-template",
            hash: "accounts",
            snippets: &[CASES_DRIVER],
            budget_ms: LAYOUT_BUDGET_MS,
        },
        browser::CaseServed {
            source: CaseSource::open(case, FIXTURE_NOW_MS, "127.0.0.1:8787"),
            now_ms: Some(FIXTURE_NOW_MS),
        },
        &[&window],
        &preferences,
    )
    .result
}

/// The window column heads every Accounts table of the template cases draws.
const WINDOW_HEADS: [&str; 2] = ["5 h used", "7 days used"];

/// The left edge of every item in `items` whose `field` reads `head`.
fn lefts_of(items: &[Value], field: &str, head: &str) -> Vec<f64> {
    items
        .iter()
        .filter(|i| i[field] == head)
        .map(|i| edge(i, "left"))
        .collect()
}

fn assert_all_equal(at: &str, what: &str, values: &[f64], out: &Value) {
    for v in values {
        assert!(
            (v - values[0]).abs() <= LAYOUT_SLACK_PX,
            "{at}: {what} differ: {values:?}: {out:#}"
        );
    }
}

/// Every Accounts table on a view shares one column template: in each pool
/// table (and the "Not in a pool" table) the `5 h used` head and every 5 h
/// bar start at one x across the tables, the same for `7 days used`, and
/// every bar of either window is one width, at 720, 1024 and 1440 px and at
/// 1440 px with 200% text, on the dense case (pool `seats` with a long
/// seat name, pool `standby` with a short one, the windowless entries not
/// in a pool) and the paced pool (pool `seats`, where only the first
/// long-named seat reports a 7 day window, and pool `standby`). Neither the
/// page nor any table scrolls sideways. The account column is wide enough
/// for its names: every short name (`seat-1 (s1)`, `spare (sp)`,
/// `bed-claude`) draws on one line, and no line of a long name that wraps
/// holds fewer than `SEAT_LINE_MIN` characters (no dash alone on a line).
/// The paced pool's long names cover each shape a name breaks by: hyphens,
/// underscores, no separator at all, and an underscore at the end, and two
/// carry a long login label (`team_research_west`, `northbound_lab`); each
/// breaks only after a separator when it has one inside it, no line starts
/// with its label, its lines spell it with its spaces, and it draws inside
/// its cell (assert_seat_names_break_cleanly). Positive controls: the setup applied,
/// at least two tables drew bars, each head appears in every table, the
/// long name wraps (it draws taller than the shortest name, one line, and
/// over more than one line box), and the paced pool drew a long label.
///
/// Mutation checks: let the account column size to its content (drop
/// `table-layout: fixed` from `.acct-table`) -> red (the window columns start
/// at a different x in the long-named table); give one window column its
/// own width (`.acct-col-win + .acct-col-win { width: 14rem; }`) -> red (the
/// 7 days bars draw wider than the 5 h bars); drop the floor from
/// `.acct-col-seat` (`width: calc(var(--col-acct-seat-share) * 100cqi)`) ->
/// red at 720 px (`seat-1 (s1)` on two lines); cut seat names at `-`
/// alone in seatNameCut -> red (the underscore name breaks inside a piece);
/// hold a long label whole to the entry's last character (seatLabelGlue
/// returning `label.length`) -> red at 720 px (the long label runs out of
/// its cell); cut an entry that ends in a separator at 0 again -> red (the
/// trailing-underscore name breaks inside a piece); write a long label's
/// middle without its <wbr>s -> red (`t)` alone on a line); drop the
/// `.acct-name-end` rule, or hold none of a long label's opening to the
/// entry -> red (`(northbound_` starts a line).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_accounts_tables_share_one_column_template() {
    use crate::handlers::status::ui_case_fixtures::UiCase;
    for case in [UiCase::Dense, UiCase::PacedPool] {
        for setup in TOP_BAR_SETUPS {
            let at = format!("{} Accounts at {}", case.token(), setup.name);
            let out = accounts_template(setup, case);
            assert_ran_in(setup, &out);
            assert_eq!(out["page_scrolls_sideways"], false, "{at}: {out:#}");
            let tables = list(&out, "tables");
            for table in tables {
                assert_eq!(table["scrolls"], false, "{at}: {table:#}");
            }
            let heads: Vec<Value> = tables
                .iter()
                .flat_map(|t| list(t, "heads").clone())
                .collect();
            let bars: Vec<Value> = tables
                .iter()
                .flat_map(|t| list(t, "bars").clone())
                .collect();
            let with_bars = tables
                .iter()
                .filter(|t| !list(t, "bars").is_empty())
                .count();
            assert!(with_bars >= 2, "positive control: {at}: {out:#}");
            for head in WINDOW_HEADS {
                let head_lefts = lefts_of(&heads, "text", head);
                assert_eq!(head_lefts.len(), tables.len(), "{at}: `{head}`: {out:#}");
                assert_all_equal(&at, &format!("`{head}` heads"), &head_lefts, &out);
                let bar_lefts = lefts_of(&bars, "head", head);
                assert!(
                    !bar_lefts.is_empty(),
                    "positive control: {at}: `{head}`: {out:#}"
                );
                assert_all_equal(&at, &format!("`{head}` bars"), &bar_lefts, &out);
            }
            let widths: Vec<f64> = bars.iter().map(|b| edge(b, "width")).collect();
            assert_all_equal(&at, "bar widths", &widths, &out);
            let names: Vec<&Value> = tables.iter().flat_map(|t| list(t, "names")).collect();
            let shortest = names
                .iter()
                .map(|n| edge(n, "height"))
                .fold(f64::INFINITY, f64::min);
            let long = names
                .iter()
                .find(|n| n["text"].as_str().is_some_and(|t| t.contains("northwind")))
                .unwrap_or_else(|| panic!("{at}: no long name drawn: {out:#}"));
            assert!(
                edge(long, "height") > shortest * 1.5,
                "positive control: {at}: the long name does not wrap: {out:#}"
            );
            assert_seat_names_break_cleanly(&at, &names, &out);
            if matches!(case, UiCase::PacedPool) {
                assert!(
                    names.iter().any(|n| n["text"]
                        .as_str()
                        .is_some_and(|t| t.ends_with(" (team_research_west)"))),
                    "positive control: {at}: no long label: {out:#}"
                );
            }
        }
    }
}

/// The fewest characters a line of a wrapped seat name may hold: `(s5)`.
const SEAT_LINE_MIN: usize = 4;

/// The characters a seat's entry name may break after.
const SEAT_NAME_SEPARATORS: [char; 3] = ['-', '_', '.'];

/// Each name in `names` draws inside its cell's content box. Each short
/// name draws on one line, and each line of a long one (a name holding
/// `northwind`) holds at least `SEAT_LINE_MIN` characters. The lines read
/// as the name with its spaces, a space dropped only where a line breaks;
/// no line starts with the label; and a name with a separator inside its
/// entry breaks only after one.
fn assert_seat_names_break_cleanly(at: &str, names: &[&Value], out: &Value) {
    let mut wrapped = 0;
    for name in names {
        let text = name["text"].as_str().expect("a name");
        let lines: Vec<&str> = list(name, "lines")
            .iter()
            .map(|l| l.as_str().expect("a line").trim())
            .collect();
        assert_lines_spell(text, &lines, &format!("{at}: {name:#}"));
        assert!(
            edge(name, "right") <= edge(name, "cell_right") + LAYOUT_SLACK_PX,
            "{at}: a seat name runs out of its cell: {name:#}"
        );
        if !text.contains("northwind") {
            assert_eq!(lines.len(), 1, "{at}: a short name wraps: {name:#}");
            continue;
        }
        wrapped += 1;
        assert!(lines.len() > 1, "positive control: {at}: {name:#}");
        for line in &lines {
            assert!(
                line.chars().count() >= SEAT_LINE_MIN,
                "{at}: a seat name line holds only `{line}`: {name:#}"
            );
        }
        for line in &lines {
            assert!(
                !line.starts_with('('),
                "{at}: the label is alone on its line: {name:#}"
            );
        }
        let entry = text.split(" (").next().expect("an entry");
        let inner = entry.trim_end_matches(SEAT_NAME_SEPARATORS);
        if inner.contains(SEAT_NAME_SEPARATORS) {
            for line in &lines[..lines.len() - 1] {
                assert!(
                    line.ends_with(SEAT_NAME_SEPARATORS),
                    "{at}: `{line}` breaks inside a piece: {name:#}"
                );
            }
        }
    }
    assert!(wrapped > 0, "positive control: {at}: no long name: {out:#}");
}

/// The drawn `lines` (each trimmed) spell `text` in order with its spaces,
/// a space dropped only where a line breaks.
fn assert_lines_spell(text: &str, lines: &[&str], context: &str) {
    let mut rest = text;
    for line in lines {
        rest = rest.trim_start();
        assert!(
            rest.starts_with(line),
            "a drawn line `{line}` is not the name's next text `{rest}`: {context}"
        );
        rest = &rest[line.len()..];
    }
    assert!(rest.trim().is_empty(), "`{rest}` is not drawn: {context}");
}

/// A window narrower than the account column needs for an ordinary name.
const NARROW: Setup = Setup {
    name: "760 px, default text",
    width: 760,
    font_px: 16,
};

/// An ordinary account name, with its label or ending in it, draws on one
/// line on Accounts at 1440 px. At 760 px, where neither fits its column,
/// each breaks after its hyphens and the label stays with the entry's last
/// piece.
///
/// Mutation checks: put the account column's share back to 0.17 -> red at
/// 1440 px (`anthropic-lab-west (plant)` on two lines); draw the name as one
/// text in acctHead (cfgName) -> red at 760 px (`(plant)` alone on a line).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_an_ordinary_account_name_is_one_line_when_it_fits() {
    use crate::handlers::status::ui_case_fixtures::UiCase;
    let rows: [(&Setup, [&[&str]; 3]); 2] = [
        (
            &DEFAULT_TEXT,
            [
                &["seat-a"],
                &["anthropic-laboratory"],
                &["anthropic-lab-west (plant)"],
            ],
        ),
        (
            &NARROW,
            [
                &["seat-a"],
                &["anthropic-", "laboratory"],
                &["anthropic-", "lab-", "west (plant)"],
            ],
        ),
    ];
    for (setup, expected) in rows {
        let out = accounts_template(setup, UiCase::NamedSeats);
        assert_ran_in(setup, &out);
        let lines: Vec<Vec<&str>> = list(&out, "tables")
            .iter()
            .flat_map(|t| list(t, "names"))
            .map(|n| {
                list(n, "lines")
                    .iter()
                    .map(|l| l.as_str().expect("a line").trim())
                    .collect()
            })
            .collect();

        assert_eq!(lines, expected, "{}: {out:#}", setup.name);
    }
}

/// The dense case's Traffic and Config tables at 1024 px in `theme`, at the
/// default text size: every drawn body row and every figure cell.
fn dense_table_rows(theme: &str) -> Value {
    use crate::handlers::status::panel_fixtures::FIXTURE_NOW_MS;
    use crate::handlers::status::ui_case_fixtures::{CaseSource, UiCase};
    let preferences = json!({ "webkit": { "webprefs": { "default_font_size": 16 } } });
    browser::run_case_scenario_in_profile(
        &browser::Scenario {
            name: "case-table-rows",
            hash: "traffic",
            snippets: &[CASES_DRIVER],
            budget_ms: LAYOUT_BUDGET_MS,
        },
        browser::CaseServed {
            source: CaseSource::open(UiCase::Dense, FIXTURE_NOW_MS, "127.0.0.1:8787"),
            now_ms: Some(FIXTURE_NOW_MS),
        },
        &["--window-size=1024,900", theme],
        &preferences,
    )
    .result
}

/// The least and most height of a one-line table row at the default text
/// size, in CSS px.
const ROW_PX: (f64, f64) = (44.0, 52.0);

/// The least body rows each view's tables draw on the dense case: Traffic
/// its ten models, Config its 31 models, fifteen routing providers and
/// ten retry classes.
const DENSE_MIN_ROWS: [(&str, usize); 2] = [("traffic", 10), ("config", 50)];

/// The Config tables on the dense case that hold figures, each with its
/// figure column heads. Every other drawn Config table holds none.
const CONFIG_FIGURE_COLUMNS: [(&str, &[&str]); 2] = [
    ("config-providers", &["Rate limit"]),
    ("config-classes", &["Retry cap"]),
];

/// Table rows are one roomy pitch and figures read as one column: on the
/// dense case at 1024 px, dark, default text, every one-line body row of
/// the Traffic and Config tables is 44-52 px tall and a row of several
/// lines is at least that, and every figure cell is right-aligned, in the
/// UI sans with tabular figures, holding no monospace. Positive controls:
/// the theme, width and text size applied, at least ten one-line rows were
/// measured, each view drew at least its dense row count, Traffic drew
/// figures, and Config drew exactly its figure columns with one figure per
/// row in each.
///
/// Mutation checks: drop `height: var(--row-min)` from the body cells ->
/// red (rows of about 35 px);
/// set `th.num, td.num` to `text-align: left` -> red; set its
/// `font-family` to `var(--font-mono)` -> red; author the retry class
/// `Retry cap` column with `C(` instead of `N(` -> red (Config's figure
/// columns lose one).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_table_rows_are_44_to_52_px_and_figures_right_aligned() {
    let out = dense_table_rows(EDGE_THEMES[0].0);

    assert_eq!(out["root_font_px"].as_f64(), Some(16.0), "{out:#}");
    assert_eq!(out["inner_width"].as_u64(), Some(1024), "{out:#}");
    assert_eq!(out["dark"], true, "{out:#}");
    let mut one_line = 0;
    for (view, least) in DENSE_MIN_ROWS {
        let rows = list(&out[view], "rows");
        assert!(
            rows.len() >= least,
            "{view} drew {} table rows, fewer than {least}: {out:#}",
            rows.len()
        );
        for row in rows {
            let height = edge(row, "height");
            assert!(height >= ROW_PX.0 - 0.5, "{view}: a short row: {row:#}");
            if row["lines"].as_u64() == Some(1) {
                one_line += 1;
                assert!(height <= ROW_PX.1 + 0.5, "{view}: a tall row: {row:#}");
            }
        }
    }
    assert!(one_line >= 10, "only {one_line} one-line rows: {out:#}");
    let figures = list(&out["traffic"], "figures");
    assert!(figures.len() >= 10, "Traffic drew few figures: {out:#}");
    assert_config_figure_columns(&out["config"]);
    for view in ["traffic", "config"] {
        for cell in list(&out[view], "figures") {
            assert_eq!(cell["text_align"], "right", "{view}: {cell:#}");
            assert_eq!(cell["numeric"], "tabular-nums", "{view}: {cell:#}");
            assert_eq!(cell["mono_inside"], false, "{view}: {cell:#}");
            let family = cell["font_family"].as_str().expect("a face");
            assert!(!family.contains("monospace"), "{view}: {cell:#}");
        }
    }
}

/// The tables whose row heads are identifiers a reader copies, set in
/// monospace: Traffic's group (a model, alias, provider or seat name) and
/// Config's model, alias, credential and routing provider, pool and
/// capability target tables. Every other table's row heads are words.
const IDENTIFIER_ROW_HEADS: [&str; 7] = [
    "traffic-groups",
    "config-models",
    "config-aliases",
    "config-activation",
    "config-providers",
    "config-pools",
    "config-capabilities",
];

/// Row heads take the monospace face only where they are identifiers: on
/// the dense case at 1024 px, every Traffic and Config row head of a table
/// in `IDENTIFIER_ROW_HEADS` is in monospace and every other one, the
/// Config retry classes among them, is in the UI sans. Positive controls:
/// the retry-class table and the Config models table each drew row heads.
///
/// Mutation checks: put `font-family: var(--font-mono)` back on
/// `tbody th[scope="row"]` -> red (the retry classes); author the retry
/// class column with `K(` -> red; author the Config models column with
/// `R(` -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_row_heads_are_monospace_only_for_identifiers() {
    let out = dense_table_rows(EDGE_THEMES[0].0);

    let mut drawn = std::collections::BTreeSet::new();
    let mut wrong = Vec::new();
    for view in ["traffic", "config"] {
        for head in list(&out[view], "row_heads") {
            let table = head["table"].as_str().expect("a table id");
            drawn.insert(table.to_owned());
            let mono = head["font_family"]
                .as_str()
                .expect("a face")
                .contains("monospace");
            if mono != IDENTIFIER_ROW_HEADS.contains(&table) {
                wrong.push(head);
            }
        }
    }
    for table in ["config-classes", "config-models"] {
        assert!(drawn.contains(table), "{table} drew no row head: {drawn:?}");
    }
    assert_eq!(wrong, Vec::<&Value>::new(), "{out:#}");
}

/// Config drew exactly the figure columns `CONFIG_FIGURE_COLUMNS` names, and
/// each of those tables drew one figure cell per column on every body row.
fn assert_config_figure_columns(config: &Value) {
    let heads = config["numeric_heads"]
        .as_object()
        .expect("the figure heads per table");
    let mut drawn: Vec<(&str, Vec<&str>)> = heads
        .iter()
        .filter_map(|(table, names)| {
            let names: Vec<&str> = names
                .as_array()
                .expect("head names")
                .iter()
                .map(|n| n.as_str().expect("a head"))
                .collect();
            (!names.is_empty()).then_some((table.as_str(), names))
        })
        .collect();
    let mut expected: Vec<(&str, Vec<&str>)> = CONFIG_FIGURE_COLUMNS
        .iter()
        .map(|(table, names)| (*table, names.to_vec()))
        .collect();
    drawn.sort_unstable();
    expected.sort_unstable();
    assert_eq!(drawn, expected, "Config figure columns: {config:#}");
    for (table, names) in CONFIG_FIGURE_COLUMNS {
        let rows = list(config, "rows")
            .iter()
            .filter(|r| r["table"] == table)
            .count();
        let cells = list(config, "figures")
            .iter()
            .filter(|f| f["table"] == table)
            .count();
        assert!(rows > 0, "{table} drew no row: {config:#}");
        assert_eq!(
            cells,
            rows * names.len(),
            "{table}: one figure per column on every row: {config:#}"
        );
    }
}

/// Every view has one level-one heading, "routectl status", hidden from the
/// eye and first in the page, and no heading under it skips a level, with
/// every table row opened. Control: every view draws headings of its own.
///
/// Mutation check: drop the `h1` in dashboard.html -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_layout_every_view_has_one_page_heading_and_no_skipped_level() {
    let out = run_in_setup(
        &DEFAULT_TEXT,
        "layout-headings",
        "now",
        LAYOUT_BUDGET_MS * 3,
    );

    for (view, _) in VIEWS {
        let headings = list(&out, view);
        assert!(headings.len() > 1, "control, {view}: {out:#}");
        assert_eq!(
            headings[0],
            json!({ "level": 1, "text": "routectl status", "hidden": true }),
            "{view}: {out:#}"
        );
        let levels: Vec<u64> = headings
            .iter()
            .map(|h| h["level"].as_u64().expect("a level"))
            .collect();
        assert_eq!(levels.iter().filter(|l| **l == 1).count(), 1, "{view}");
        for (pair, heading) in levels.windows(2).zip(&headings[1..]) {
            assert!(pair[1] <= pair[0] + 1, "{view}: {heading:#} after {pair:?}");
        }
    }
}
