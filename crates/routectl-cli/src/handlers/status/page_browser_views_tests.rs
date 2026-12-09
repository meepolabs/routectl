// The six views in headless Chrome: each renders its sections from the
// populated fixtures, an old tab token opens its successor view, and the
// window picker is live only on the windowed views. `include!`d into a child
// module of `page::tests` beside `browser`; every test here is `#[ignore]` and
// runs with `cargo test -p routectl-cli page_browser -- --ignored`.

use serde_json::Value;

const VIEWS_DRIVER: &str = include_str!("page_browser_views_driver.js");

const VIEW_BUDGET_MS: u64 = 15_000;

fn views_scenario(name: &'static str, hash: &'static str) -> browser::Scenario {
    browser::Scenario {
        name,
        hash,
        snippets: &[VIEWS_DRIVER],
        budget_ms: VIEW_BUDGET_MS,
    }
}

fn titles(report: &Value) -> Vec<&str> {
    report["titles"]
        .as_array()
        .expect("section titles")
        .iter()
        .map(|t| t.as_str().expect("a title is text"))
        .collect()
}

/// One view as the tests expect to find it: the section titles it must show,
/// the titles that belong to another view and must not, and whether its
/// figures follow the window picker.
struct ViewCase {
    id: &'static str,
    shows: &'static [&'static str],
    omits: &'static [&'static str],
    windowed: bool,
}

const VIEW_CASES: &[ViewCase] = &[
    ViewCase {
        id: "now",
        shows: &["Providers"],
        omits: &["Accounts by pool", "Fallback chains"],
        windowed: true,
    },
    ViewCase {
        id: "accounts",
        shows: &["Accounts by pool", "Background jobs"],
        omits: &["Model lanes", "Fallback chains"],
        windowed: true,
    },
    ViewCase {
        id: "traffic",
        shows: &["By model"],
        omits: &[
            "Accounts by pool",
            "Model lanes",
            "Fallback chains",
            "Live target state",
            "Estimated step attribution",
        ],
        windowed: true,
    },
    ViewCase {
        id: "models",
        shows: &["Model lanes"],
        omits: &["Accounts by pool", "Fallback chains", "Dispatch targets"],
        windowed: false,
    },
    ViewCase {
        id: "config",
        shows: &["Aliases", "Routing providers", "Retry classes"],
        omits: &["Accounts by pool", "Model lanes"],
        windowed: false,
    },
    ViewCase {
        id: "doctor",
        shows: &["Findings", "Capability writes"],
        omits: &["Accounts by pool", "Model lanes", "Capability matrix"],
        windowed: false,
    },
];

fn assert_renders_content(case: &ViewCase, report: &Value) {
    let id = case.id;
    assert_eq!(report["view"], id, "`#{id}` selects its own tab");
    assert_eq!(
        report["hash"],
        format!("#{id}"),
        "`#{id}` is already canonical"
    );
    assert_eq!(
        report["visible_panes"],
        serde_json::json!([format!("pane-{id}")]),
        "only the `{id}` pane is shown"
    );
    assert_eq!(
        report["error_cards"], 0,
        "`{id}` shows an error card: {report:#}"
    );
    assert!(
        report["text_length"].as_u64().unwrap_or(0) > 0,
        "`{id}` rendered no text"
    );
    let shown = titles(report);
    assert!(!shown.is_empty(), "`{id}` rendered no section");
    for title in case.shows {
        assert!(shown.contains(title), "`{id}` lacks `{title}`: {shown:?}");
    }
    for title in case.omits {
        assert!(
            !shown.contains(title),
            "`{id}` carries `{title}`: {shown:?}"
        );
    }
}

fn assert_picker(case: &ViewCase, report: &Value) {
    let id = case.id;
    let picker = &report["picker"];
    let disabled = picker["disabled"].as_array().expect("picker buttons");
    assert_eq!(disabled.len(), 6, "the picker has its six windows");
    if case.windowed {
        assert_eq!(picker["windowless"], "false", "`{id}` dims the picker");
        assert_eq!(picker["trigger_windowless"], "false", "`{id}`: {picker:#}");
        assert_eq!(picker["trigger_disabled"], false, "`{id}`: {picker:#}");
        assert!(
            disabled.iter().all(|d| d == false),
            "`{id}` disables a window: {picker:#}"
        );
        assert_eq!(
            picker["trigger_text"], "Today",
            "`{id}`: the button names the range: {picker:#}"
        );
        assert!(
            picker["slot"]
                .as_str()
                .is_some_and(|s| s.ends_with(" req") && s.starts_with(|c: char| c.is_ascii_digit())),
            "`{id}`: the slot carries the count and no span word: {picker:#}"
        );
    } else {
        assert_eq!(
            picker["windowless"], "true",
            "`{id}` leaves the picker live"
        );
        assert_eq!(picker["trigger_windowless"], "true", "`{id}`: {picker:#}");
        assert_eq!(picker["trigger_disabled"], true, "`{id}`: {picker:#}");
        assert!(
            disabled.iter().all(|d| d == true),
            "`{id}` leaves a window enabled: {picker:#}"
        );
        assert_eq!(
            picker["slot"], "Current state",
            "`{id}` names its span beside the picker: {picker:#}"
        );
        assert_eq!(
            picker["group_title"], "",
            "`{id}`: no tooltip repeats the label: {picker:#}"
        );
        assert_eq!(
            picker["pressed"],
            Value::Null,
            "`{id}` shows a range pressed: {picker:#}"
        );
    }
}

/// Each view opened by its own id shows its own sections and no error card,
/// and the picker is live exactly on the windowed views.
///
/// Mutation check: give `models` a null span in VIEWS -> red (picker live).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_each_view_renders_its_sections_from_the_fixtures() {
    for case in VIEW_CASES {
        let hash: &'static str = case.id;
        let report = browser::run_scenario(&views_scenario("view-content", hash)).result;

        assert_renders_content(case, &report);
        assert_picker(case, &report);
    }
}

/// The pressed look of one picker button, read from its computed style.
fn looks_pressed(button: &Value) -> bool {
    button["shadow"] != "none"
}

/// The pressed state of one picker button, read from its attribute.
fn has_pressed_attribute(button: &Value) -> bool {
    button["pressed"] == "true"
}

/// The windows of the picker buttons `is_pressed` holds for.
fn pressed_windows(buttons: &Value, is_pressed: fn(&Value) -> bool) -> Vec<&str> {
    buttons
        .as_array()
        .expect("picker buttons")
        .iter()
        .filter(|b| is_pressed(b))
        .map(|b| b["window"].as_str().expect("a window id"))
        .collect()
}

/// On a windowless view no range is pressed, by attribute or by look, and
/// the range picked before it comes back pressed on the next windowed view.
/// Positive control: on Traffic, before and after, Week is the one button
/// with the pressed attribute and the pressed look.
///
/// Mutation check: drop `!windowless &&` from updateWindowSel -> red (Week
/// pressed on Models).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_a_windowless_view_shows_no_range_pressed_and_keeps_it() {
    let out =
        browser::run_scenario(&views_scenario("view-range-across-windowless", "traffic")).result;

    for side in ["traffic", "back"] {
        assert_eq!(
            pressed_windows(&out[side], has_pressed_attribute),
            ["week"],
            "{side}: {out:#}"
        );
        assert_eq!(
            pressed_windows(&out[side], looks_pressed),
            ["week"],
            "{side}: {out:#}"
        );
    }
    assert_eq!(out["models_picker"]["windowless"], "true", "{out:#}");
    assert!(
        pressed_windows(&out["models"], has_pressed_attribute).is_empty(),
        "{out:#}"
    );
    assert!(
        pressed_windows(&out["models"], looks_pressed).is_empty(),
        "{out:#}"
    );
    let backgrounds: std::collections::BTreeSet<&str> = out["models"]
        .as_array()
        .expect("picker buttons")
        .iter()
        .map(|b| b["background"].as_str().expect("a color"))
        .collect();
    assert_eq!(backgrounds.len(), 1, "one button is filled: {out:#}");
    assert_eq!(out["back_hash"], "#traffic?range=week", "{out:#}");
}

/// The positive control for the error-card count above: a broken QUERY
/// answer shows its card inside Now while the GET-backed sections render.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_a_broken_source_shows_its_error_card_inside_the_view() {
    let report = browser::run_scenario(&views_scenario("view-content-query-broken", "now")).result;

    assert_eq!(report["view"], "now");
    assert_eq!(report["error_cards"], 1, "{report:#}");
    assert!(titles(&report).contains(&"Needs attention"), "{report:#}");
}

/// An old tab token opens the view that took over its content and the hash
/// is rewritten to that view's id, a window segment kept as the range.
///
/// Mutation check: drop `health: 'accounts'` from LEGACY_VIEW_IDS -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_old_tab_tokens_open_their_successor_view() {
    let rows: &[(&'static str, &str, &str)] = &[
        ("health", "accounts", "#accounts"),
        ("overview", "now", "#now"),
        ("usage", "traffic", "#traffic"),
        ("routing", "traffic", "#traffic"),
        ("usage/week", "traffic", "#traffic?range=week"),
        ("nowhere", "now", "#now"),
    ];
    for (hash, view, canonical) in rows {
        let report = browser::run_scenario(&views_scenario("view-content", hash)).result;

        assert_eq!(report["view"], *view, "`#{hash}` opened the wrong view");
        assert_eq!(report["hash"], *canonical, "`#{hash}` was not rewritten");
        assert_eq!(report["error_cards"], 0, "`#{hash}`: {report:#}");
    }
}

/// `#usage/week` keeps its window: Week is pressed and the QUERY asks for it.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_old_usage_link_with_a_window_opens_traffic_on_that_window() {
    let run = browser::run_scenario(&views_scenario("view-content", "usage/week"));

    assert_eq!(run.result["view"], "traffic");
    assert_eq!(run.result["picker"]["pressed"], "week");
    let asked_week = run.requests.iter().any(|r| {
        r["method"] == "QUERY"
            && r["body"]
                .as_str()
                .is_some_and(|b| b.contains("\"window\":\"week\""))
    });
    assert!(
        asked_week,
        "no QUERY asked for the week: {:#?}",
        run.requests
    );
}

/// Times read as one 24-hour clock and durations as spaced units: the poll
/// label ages the visible figures in seconds, a stale Now meter says its age
/// in minutes, and the status line of a source the daemon stopped answering
/// names its last good read as HH:MM. The page's clock starts at a fixed
/// 14:30 local, so the run cannot cross a day.
///
/// Mutation checks: return `Math.floor(sec / 60) + 'm'` in humanDuration ->
/// red (`Stale, 12m ago`); write the clock with toLocaleTimeString in
/// notCurrentText -> red (seconds, and a 12-hour time in some locales).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_times_read_24_hour_and_durations_spaced() {
    let out = browser::run_scenario(&views_scenario("view-times", "now")).result;

    assert!(
        out["clock_moved_ms"].as_u64().is_some_and(|ms| ms < 60_000),
        "the run stays inside the minute it starts in: {out:#}"
    );
    assert_eq!(out["glance_age"], "Stale, 12 min ago", "{out:#}");
    let poll = out["poll"].as_str().expect("the poll label");
    let secs = poll
        .strip_prefix("Live - ")
        .and_then(|rest| rest.strip_suffix(" s ago"))
        .unwrap_or_else(|| panic!("the poll label reads `Live - N s ago`: {poll}"));
    assert!(secs.parse::<u32>().is_ok_and(|n| n < 60), "{poll}: {out:#}");
    assert_eq!(out["status"], "Stale: last success at 14:30", "{out:#}");
}

/// The line the page script declares its clock formatter on.
const CLOCK_TEXT_DECLARED: &str = "  function clockText(atMs, nowMs) {\n";

/// One instant against one `now` (None: no usable `now`), and what the
/// page's clock and a started window's reset read for it.
struct ClockRow {
    label: &'static str,
    at_ms: f64,
    now_ms: Option<f64>,
    clock: &'static str,
    reset: Option<&'static str>,
}

/// The fixture panel's clock: Wednesday 18 Nov 2026, 17:30 in
/// `BROWSER_TIME_ZONE` (UTC+05:30).
const CLOCK_NOW_MS: f64 = crate::handlers::status::panel_fixtures::FIXTURE_NOW_MS as f64;

/// The local instants are epoch ms for the time named in UTC+05:30.
const CLOCK_ROWS: &[ClockRow] = &[
    ClockRow {
        label: "earlier the same day",
        at_ms: 1_794_992_400_000.0,
        now_ms: Some(CLOCK_NOW_MS),
        clock: "14:30",
        reset: Some("reset time passed"),
    },
    ClockRow {
        label: "just after midnight the same day",
        at_ms: 1_794_940_500_000.0,
        now_ms: Some(CLOCK_NOW_MS),
        clock: "00:05",
        reset: Some("reset time passed"),
    },
    ClockRow {
        label: "the day before, under 24 hours back",
        at_ms: 1_794_939_600_000.0,
        now_ms: Some(CLOCK_NOW_MS),
        clock: "Tue 23:50",
        reset: Some("reset time passed"),
    },
    ClockRow {
        label: "five calendar days back",
        at_ms: 1_794_540_600_000.0,
        now_ms: Some(CLOCK_NOW_MS),
        clock: "Fri 09:00",
        reset: Some("reset time passed"),
    },
    ClockRow {
        label: "six calendar days back, under six times 24 hours",
        at_ms: 1_794_493_800_000.0,
        now_ms: Some(CLOCK_NOW_MS),
        clock: "Thu 12 Nov 20:00",
        reset: Some("reset time passed"),
    },
    ClockRow {
        label: "the next day ahead",
        at_ms: 1_795_059_900_000.0,
        now_ms: Some(CLOCK_NOW_MS),
        clock: "Thu 09:15",
        reset: Some("resets Thu 09:15 (in 15 h)"),
    },
    ClockRow {
        label: "six calendar days ahead, under six times 24 hours",
        at_ms: 1_795_491_000_000.0,
        now_ms: Some(CLOCK_NOW_MS),
        clock: "Tue 24 Nov 09:00",
        reset: Some("resets Tue 09:00 (in 5 days)"),
    },
    ClockRow {
        label: "eight days ahead",
        at_ms: 1_795_694_400_000.0,
        now_ms: Some(CLOCK_NOW_MS),
        clock: "Thu 26 Nov 17:30",
        reset: Some("resets Thu 26 Nov 17:30 (in 8 days)"),
    },
    ClockRow {
        label: "no usable now",
        at_ms: 1_794_992_400_000.0,
        now_ms: None,
        clock: "Wed 18 Nov 14:30",
        reset: Some("resets Wed 18 Nov 14:30"),
    },
    ClockRow {
        label: "a finite instant past what a Date holds",
        at_ms: 1e20,
        now_ms: Some(CLOCK_NOW_MS),
        clock: "an unknown time",
        reset: None,
    },
];

/// Across a spring daylight-saving change in America/New_York (clocks go
/// forward on Sunday 14 Mar 2027): Saturday 13 Mar 12:00 EST and Friday
/// 19 Mar 12:00 EDT are six calendar days but 143 hours apart.
const DST_CLOCK_ROWS: &[ClockRow] = &[
    ClockRow {
        label: "six calendar days back across the change",
        at_ms: 1_804_957_200_000.0,
        now_ms: Some(1_805_472_000_000.0),
        clock: "Sat 13 Mar 12:00",
        reset: Some("reset time passed"),
    },
    ClockRow {
        label: "six calendar days ahead across the change",
        at_ms: 1_805_472_000_000.0,
        now_ms: Some(1_804_957_200_000.0),
        clock: "Fri 19 Mar 12:00",
        reset: Some("resets Fri 12:00 (in 5 days)"),
    },
    ClockRow {
        label: "the evening before the change, read the day after",
        at_ms: 1_804_998_600_000.0,
        now_ms: Some(1_805_040_000_000.0),
        clock: "Sat 23:30",
        reset: Some("reset time passed"),
    },
];

/// The page with its clock formatter, its reset formatter and the rows'
/// instants published on `window`, for the driver to call.
fn with_published_clock(page: String, rows: &[ClockRow]) -> String {
    assert_eq!(
        page.matches(CLOCK_TEXT_DECLARED).count(),
        1,
        "the page declares its clock formatter as this test expects"
    );
    let inputs: Vec<Value> = rows
        .iter()
        .map(|r| serde_json::json!([r.at_ms, r.now_ms]))
        .collect();
    let inputs = serde_json::to_string(&inputs).expect("the instants as JSON");
    page.replace(
        CLOCK_TEXT_DECLARED,
        &format!(
            "  window.routectlClockText = clockText;\n  \
             window.routectlWindowResetText = windowResetText;\n  \
             window.routectlClockInputs = {inputs};\n{CLOCK_TEXT_DECLARED}"
        ),
    )
}

fn assert_clock_rows(rows: &[ClockRow], time_zone: &str) {
    let scenario = views_scenario("view-clock-text", "now");
    let out = browser::run_scenario_on_patched_page_in_zone(
        &scenario,
        |page| with_published_clock(page, rows),
        time_zone,
    )
    .result;
    let drawn = out.as_array().expect("one reading per row");
    assert_eq!(drawn.len(), rows.len(), "{out:#}");
    for (row, got) in rows.iter().zip(drawn) {
        assert_eq!(got["clock"], row.clock, "clock, {}: {got:#}", row.label);
        assert_eq!(
            got["reset"],
            row.reset.map_or(Value::Null, Value::from),
            "reset, {}: {got:#}",
            row.label
        );
    }
}

/// An instant reads as HH:MM on its own day, with the weekday on another
/// day, and with the date too from six calendar days apart either way;
/// with no usable `now` the date is always given, and an instant a Date
/// cannot hold reads as an unknown time. A started window's reset beside
/// it keeps its own rule: the date from six times 24 hours ahead, since the
/// span it carries already says how far.
///
/// Mutation checks: judge the date by `Math.abs(nowMs - atMs)` against six
/// times 24 hours in clockText -> red (`Thu 20:00`, six calendar days
/// back); drop the isClockInstant test on `atMs` -> red (`undefined
/// NaN:NaN`).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_clock_text_reads_the_day_by_the_calendar() {
    assert_clock_rows(CLOCK_ROWS, browser::BROWSER_TIME_ZONE);
}

/// Across a spring daylight-saving change, six calendar days still bring
/// the date, though fewer than six times 24 hours lie between, and the
/// previous evening still reads as the day before.
///
/// Mutation check: judge the date by `Math.abs(nowMs - atMs)` against six
/// times 24 hours in clockText -> red (`Sat 12:00`).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_clock_text_keeps_the_date_across_a_daylight_saving_change() {
    assert_clock_rows(DST_CLOCK_ROWS, "America/New_York");
}
