// The shared sortable table in headless Chrome, with Config "Configured
// models" as its consumer, plus a source check that the sort registry names
// exactly the columns the tables declare sortable. `include!`d into a child
// module of `page::tests` beside `browser`; every browser test here is
// `#[ignore]` and runs with `cargo test -p routectl-cli page_browser -- --ignored`.

use serde_json::Value;

const SORT_DRIVER: &str = include_str!("page_browser_sort_driver.js");

const SORT_BUDGET_MS: u64 = 30_000;

fn sort_scenario(name: &'static str, hash: &'static str) -> browser::Scenario {
    browser::Scenario {
        name,
        hash,
        snippets: &[SORT_DRIVER],
        budget_ms: SORT_BUDGET_MS,
    }
}

/// The (nickname, provider, upstream) of every model the populated config
/// panel serves, in the order it serves them.
fn fixture_models() -> Vec<(String, String, Option<String>)> {
    let aggregate = crate::handlers::status::panel_fixtures::aggregate_json();
    let text = |m: &Value, key: &str| m[key].as_str().map(str::to_owned);
    aggregate["panels"]["config"]["data"]["models"]
        .as_array()
        .expect("the config panel carries models")
        .iter()
        .map(|m| {
            (
                text(m, "nickname").expect("a nickname"),
                text(m, "provider").expect("a provider"),
                text(m, "upstream"),
            )
        })
        .collect()
}

/// The orders below are written out by hand; this pins the fixture they were
/// read from, so a fixture change fails here rather than as a puzzling order.
fn assert_fixture_models_are_the_known_five() {
    let some = |s: &str| Some(s.to_owned());
    let expected = vec![
        (
            "bedclaude".into(),
            "bed".into(),
            some("anthropic.claude-test-v1:0"),
        ),
        ("codex-mini".into(), "codex".into(), some("gpt-5-codex")),
        ("glm".into(), "compat".into(), some("glm-5")),
        (
            "seat-sonnet".into(),
            "claude-seat".into(),
            some("claude-sonnet-4-5"),
        ),
        (
            "sonnet".into(),
            "anthropic".into(),
            some("claude-sonnet-4-5"),
        ),
    ];
    assert_eq!(fixture_models(), expected);
}

fn names(report: &Value) -> Vec<&str> {
    report["order"]
        .as_array()
        .expect("a row order")
        .iter()
        .map(|n| n.as_str().expect("a nickname"))
        .collect()
}

fn assert_table(label: &str, report: &Value, order: &[&str], sort: Value, hash: &str) {
    assert_eq!(names(report), order, "{label}: {report:#}");
    assert_eq!(report["aria_sort"], sort, "{label}: aria-sort {report:#}");
    assert_eq!(report["hash"], hash, "{label}: address");
    assert_eq!(report["details_follow_rows"], true, "{label}: detail rows");
}

/// A header click sorts the rows ascending, a second descending, each one
/// history entry with `sort=` in the address and `aria-sort` on the header;
/// a reload restores the descending order, and a third click goes back to the
/// order the builder gave.
///
/// Mutation checks: drop the `aria-sort` attribute in headerCell -> red;
/// write nothing to the address (commitViewState without `sort`) -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_a_header_click_sorts_and_the_order_survives_a_reload() {
    assert_fixture_models_are_the_known_five();
    let out = browser::run_scenario(&sort_scenario("sort-click-reload", "config")).result;

    let builder = ["bedclaude", "codex-mini", "glm", "seat-sonnet", "sonnet"];
    let asc = ["sonnet", "bedclaude", "seat-sonnet", "codex-mini", "glm"];
    let desc = ["glm", "codex-mini", "seat-sonnet", "bedclaude", "sonnet"];
    let desc_hash = "#config?sort=config-models.provider.desc";
    assert_table(
        "unsorted",
        &out["unsorted"],
        &builder,
        serde_json::json!({}),
        "#config",
    );
    assert_table(
        "ascending",
        &out["asc"],
        &asc,
        serde_json::json!({"Provider": "ascending"}),
        "#config?sort=config-models.provider.asc",
    );
    assert_eq!(out["asc"]["added"], 1, "one history entry per click");
    assert_table(
        "descending",
        &out["desc"],
        &desc,
        serde_json::json!({"Provider": "descending"}),
        desc_hash,
    );
    assert_eq!(out["desc"]["added"], 2, "one history entry per click");
    assert_table(
        "after reload",
        &out["reloaded"],
        &desc,
        serde_json::json!({"Provider": "descending"}),
        desc_hash,
    );
    assert_table(
        "third click",
        &out["cleared"],
        &builder,
        serde_json::json!({}),
        "#config",
    );
    assert_eq!(out["cleared"]["added"], 1);
}

/// The focused header button is the same node after the sort and after each
/// refresh, and an open row keeps its open state and its detail node while
/// the sort moves it. Positive controls: the sort really reordered the rows,
/// and a figure changed every round.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_a_sort_and_a_refresh_keep_the_focused_header_and_the_open_row() {
    assert_fixture_models_are_the_known_five();
    let out = browser::run_scenario(&sort_scenario("sort-keeps-nodes", "config")).result;

    let sorted_order = ["bedclaude", "seat-sonnet", "sonnet", "glm", "codex-mini"];
    assert_ne!(
        out["sorted"]["order"], out["unsorted"],
        "the sort moved no row"
    );
    let rounds = out["rounds"]["rounds"].as_array().expect("two rounds");
    assert_eq!(rounds.len(), 2);
    let obs: Vec<&Value> = std::iter::once(&out["sorted"])
        .chain(std::iter::once(&out["rounds"]["baseline"]))
        .chain(rounds)
        .collect();
    for (i, o) in obs.iter().enumerate() {
        assert_eq!(names(o), sorted_order, "observation {i}: {o:#}");
        assert_eq!(o["aria_sort"], serde_json::json!({"Upstream": "ascending"}));
        for flag in [
            "same_header",
            "header_focused",
            "same_detail",
            "expanded",
            "detail_shown",
            "details_follow_rows",
        ] {
            assert_eq!(o[flag], true, "`{flag}` broke at observation {i}: {o:#}");
        }
    }
    let figures: Vec<&Value> = std::iter::once(&out["rounds"]["baseline"])
        .chain(rounds)
        .map(|o| &o["figure"])
        .collect();
    assert_ne!(figures[0], figures[1], "the first round repainted nothing");
    assert_ne!(figures[1], figures[2], "the second round repainted nothing");
}

/// A model without an upstream sorts last in both directions, and the two
/// models sharing an upstream sort by nickname in both directions, though the
/// reading serves them in the opposite order.
///
/// Mutation checks: put absent values first (flip `aAbsent ? 1 : -1`) -> red;
/// drop the row-key tie break -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_absent_values_sort_last_and_ties_sort_by_row_key() {
    assert_fixture_models_are_the_known_five();
    let out = browser::run_scenario(&sort_scenario("sort-null-and-tie", "config")).result;

    let served = ["sonnet", "seat-sonnet", "glm", "codex-mini", "bedclaude"];
    assert_eq!(names(&out["unsorted"]), served, "{out:#}");
    assert_eq!(
        out["null_cell"], "-",
        "the absent upstream is drawn as absent"
    );
    assert_eq!(
        names(&out["asc"]),
        ["seat-sonnet", "sonnet", "glm", "codex-mini", "bedclaude"],
        "{out:#}"
    );
    assert_eq!(
        names(&out["desc"]),
        ["codex-mini", "glm", "seat-sonnet", "sonnet", "bedclaude"],
        "{out:#}"
    );
}

/// Two models sharing a nickname make the models section an error card and
/// leave every other config section drawn. The same page before the duplicate
/// arrives is the control: models drawn, no error card.
///
/// Mutation check: skip checkRowKeys in fillRows -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_a_duplicate_row_key_errors_only_its_section() {
    let out = browser::run_scenario(&sort_scenario("sort-duplicate-key", "config")).result;

    let others = [
        "config-aliases",
        "config-providers",
        "config-capabilities",
        "config-activation",
        "config-classes",
    ];
    let tables = |o: &Value| -> Vec<String> {
        o["tables"]
            .as_array()
            .expect("table ids")
            .iter()
            .map(|t| t.as_str().expect("an id").to_owned())
            .collect()
    };
    let clean = &out["clean"];
    assert_eq!(clean["error_cards"], 0, "{out:#}");
    assert!(
        tables(clean).contains(&"config-models".to_owned()),
        "{out:#}"
    );

    let dup = &out["duplicate"];
    assert_eq!(dup["error_cards"], 1, "{out:#}");
    assert!(
        !tables(dup).contains(&"config-models".to_owned()),
        "{out:#}"
    );
    for id in others {
        assert!(
            tables(dup).contains(&id.to_owned()),
            "`{id}` vanished: {out:#}"
        );
    }
    let titles = dup["titles"].as_array().expect("titles");
    assert!(!titles.contains(&Value::from("Models")), "{out:#}");
    assert!(titles.contains(&Value::from("Aliases")), "{out:#}");
}

/// Chrome switches that pin the page's color scheme, labelled by theme.
const THEMES: &[(&str, &str)] = &[
    ("dark", "--blink-settings=preferredColorScheme=0"),
    ("light", "--blink-settings=preferredColorScheme=1"),
];

/// Only the sorted column carries a mark at rest: an unpressed sortable
/// header draws none, nor does a plain header, and pressing a header gives
/// it `^` then `v` while the others stay bare. Keyboard focus on an unpressed
/// header shows the neutral hint in the faint color, so the header still
/// reads as sortable; on the pressed header focus keeps its direction.
/// Positive control: the two themes resolve the faint color differently, so
/// a match in each is not one fixed color.
///
/// Mutation checks: `--sort-mark: " ^v" / ""` on `.sort-btn` -> red (a mark
/// at rest); drop the `:focus-visible` selector that sets it -> red (no hint
/// on focus).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_only_the_sorted_header_shows_a_mark_at_rest() {
    let mut faint_by_theme = Vec::new();
    for (theme, switch) in THEMES {
        let scenario = sort_scenario("sort-mark", "config");
        let out = browser::run_scenario_with(&scenario, &[switch]).result;

        assert_eq!(out["unpressed"]["content"], "none", "{theme}: {out:#}");
        assert_eq!(
            out["other_unpressed"]["content"], "none",
            "{theme}: {out:#}"
        );
        assert_eq!(out["plain_header"]["has_button"], false, "{theme}: {out:#}");
        assert_eq!(out["plain_header"]["after"], "none", "{theme}: {out:#}");
        assert_eq!(
            out["ascending"]["content"],
            Value::from("\" ^\" / \"\""),
            "{theme}: {out:#}"
        );
        assert_eq!(
            out["descending"]["content"],
            Value::from("\" v\" / \"\""),
            "{theme}: {out:#}"
        );
        assert_eq!(
            out["ascending"]["color"], out["ascending"]["label_color"],
            "{theme}: {out:#}"
        );

        let focused = &out["unpressed_focused"];
        assert_eq!(focused["focus_visible"], true, "{theme}: {out:#}");
        assert_eq!(
            focused["content"],
            Value::from("\" ^v\" / \"\""),
            "{theme}: {out:#}"
        );
        assert_eq!(focused["color"], out["faint"], "{theme}: {out:#}");
        assert_eq!(
            out["pressed_focused"]["content"],
            Value::from("\" v\" / \"\""),
            "{theme}: {out:#}"
        );
        faint_by_theme.push(out["faint"].clone());
    }
    assert_ne!(
        faint_by_theme[0], faint_by_theme[1],
        "the theme switch applied"
    );
}

/// The rounding between a range's box and a pseudo-element's used `left`.
const SUBPIXEL: f64 = 0.5;

fn edge(report: &Value, part: &str, side: &str) -> f64 {
    report[part][side]
        .as_f64()
        .unwrap_or_else(|| panic!("no {part}.{side}: {report:#}"))
}

/// A mark drawn beside a header's label and inside its focus ring: clear of
/// the label (after it on a left-aligned header, before it on a right-aligned
/// one), clear of the ring's 2px stroke on both sides, and of non-zero width.
fn assert_mark_inside_ring(at: &str, o: &Value, out: &Value) {
    assert_eq!(o["focus_visible"], true, "{at}: {out:#}");
    assert_eq!(o["ring"]["style"], "solid", "{at}: {out:#}");
    assert!(
        edge(o, "mark", "width") > 0.0,
        "{at}: no mark drawn: {out:#}"
    );
    let label_left = o["label_left"].as_f64().expect("label start");
    let label_right = o["label_right"].as_f64().expect("label end");
    assert!(
        edge(o, "mark", "left") >= label_right - SUBPIXEL
            || edge(o, "mark", "right") <= label_left + SUBPIXEL,
        "{at}: the mark is drawn over the label: {out:#}"
    );
    assert!(
        edge(o, "mark", "right") <= edge(o, "ring", "right") - 2.0,
        "{at}: the mark is drawn past the focus ring: {out:#}"
    );
    assert!(
        edge(o, "mark", "left") >= edge(o, "ring", "left") + 2.0,
        "{at}: the mark is drawn before the focus ring: {out:#}"
    );
}

/// The neutral hint on a keyboard-focused unpressed header draws after its
/// label and inside its focus ring, clear of the ring's 2px stroke, and so
/// does a pressed header's own mark; the header is as wide with the hint
/// shown as at rest. Read from the drawn boxes: the button grown by its
/// outline, the label's text, and the hint's used position and width.
/// Positive control: the hint is the one drawn (its content, and a non-zero
/// width), and the ring is a solid outline.
///
/// Mutation checks: drop the right padding from `.sort-btn` -> red (no room
/// kept, so the hint lands over the label); set `.sort-btn::after` `left: 0`
/// -> red (over the label); put back the out-of-flow `left: 100%` -> red
/// (the hint past the ring).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_the_focus_ring_encloses_the_sort_hint() {
    let out = browser::run_scenario(&sort_scenario("sort-hint-box", "config")).result;

    for at in ["focused", "pressed_focused"] {
        let o = &out[at];
        assert_mark_inside_ring(at, o, &out);
        assert!(
            edge(o, "mark", "left") >= o["label_right"].as_f64().expect("label edge") - SUBPIXEL,
            "{at}: a left-aligned header draws its mark after the label: {out:#}"
        );
    }
    assert_eq!(
        out["focused"]["content"],
        Value::from("\" ^v\" / \"\""),
        "{out:#}"
    );
    assert_eq!(
        out["pressed_focused"]["content"],
        Value::from("\" ^\" / \"\""),
        "{out:#}"
    );
    assert_eq!(out["rest"]["content"], "none", "{out:#}");
    assert_eq!(
        out["rest"]["header_width"], out["focused"]["header_width"],
        "the header changed width when the hint appeared: {out:#}"
    );
    assert_eq!(
        out["rest"]["button"]["width"], out["focused"]["button"]["width"],
        "{out:#}"
    );
}

/// How far a header label's right edge may sit from its figures': the
/// rounding between a text range's box and a cell's.
const ALIGN_SLACK: f64 = 1.0;

/// In every state of the numeric scenario the header's label ends on the
/// right edge its figures share and the header keeps its resting width.
fn assert_numeric_label_on_figures_edge(setup: &str, out: &Value) {
    for at in ["rest", "focused", "pressed", "pressed_focused"] {
        let o = &out[at];
        assert_eq!(o["header_num"], true, "{setup} {at}: premise: {out:#}");
        let figures = o["figure_rights"].as_array().expect("figure edges");
        assert!(!figures.is_empty(), "{setup} {at}: no figures: {out:#}");
        let label = o["label_right"].as_f64().expect("label end");
        for figure in figures {
            let figure = figure.as_f64().expect("a figure edge");
            assert!(
                (label - figure).abs() <= ALIGN_SLACK,
                "{setup} {at}: the label ends at {label}, its figures at {figure}: {out:#}"
            );
        }
        for line in o["line_rights"].as_array().expect("the label's lines") {
            let line = line.as_f64().expect("a line's end");
            assert!(
                (line - label).abs() <= ALIGN_SLACK,
                "{setup} {at}: a line of the label ends at {line}, not {label}: {out:#}"
            );
        }
        assert_eq!(
            o["header_width"], out["rest"]["header_width"],
            "{setup} {at}: the header changed width: {out:#}"
        );
    }
}

/// A mark drawn inside its header cell: the widest mark and its gap fit the
/// room the header keeps, so neither spills into the next column.
fn assert_mark_inside_cell(at: &str, o: &Value, out: &Value) {
    assert!(
        edge(o, "mark", "left") >= edge(o, "cell", "left") - SUBPIXEL,
        "{at}: the mark starts before its header cell: {out:#}"
    );
    assert!(
        edge(o, "mark", "right") <= edge(o, "cell", "right") + SUBPIXEL,
        "{at}: the mark ends past its header cell: {out:#}"
    );
}

/// A right-aligned (numeric) sortable header, Traffic REQUESTS, ends its
/// label on the right edge its figures share, at rest, keyboard-focused,
/// sorted, and sorted and focused, at 720, 1024 and 1440 px; its hint and
/// sorted mark sit inside its focus ring and its header cell, and the
/// header keeps one width through all four states.
///
/// Mutation checks: put the trailing `--sort-mark-room` padding back on
/// `th.num .sort-btn` -> red (the label ends short of its figures); drop
/// `transform` from `th.num .sort-btn::before` -> red (the mark lands over
/// the label); set `--sort-mark-room` to `0.5em` -> red (the hint leaves its
/// focus ring, and with the ring check off, its header cell at 720 px).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_a_numeric_sort_header_ends_on_its_figures_edge() {
    for width in [720_u32, 1024, 1440] {
        let window = format!("--window-size={width},900");
        let out = browser::run_scenario_with(
            &sort_scenario("sort-hint-box-numeric", "traffic"),
            &[&window],
        )
        .result;
        assert_eq!(
            out["inner_width"].as_u64(),
            Some(u64::from(width)),
            "{out:#}"
        );

        assert_numeric_label_on_figures_edge(&width.to_string(), &out);
        for at in ["focused", "pressed_focused"] {
            assert_mark_inside_ring(&format!("{width} {at}"), &out[at], &out);
            assert_mark_inside_cell(&format!("{width} {at}"), &out[at], &out);
        }
        assert_eq!(out["rest"]["content"], "none", "{width}: {out:#}");
        assert_eq!(
            out["focused"]["content"],
            Value::from("\" ^v\" / \"\""),
            "{width}: {out:#}"
        );
        assert_eq!(
            out["pressed"]["content"],
            Value::from("\" ^\" / \"\""),
            "{width}: {out:#}"
        );
    }
}

/// How far apart two drawn gaps may be and still read as one: a pixel.
const GAP_SLACK: f64 = 1.0;

/// The space kept between a right-aligned header's mark and its label, in
/// the header's own em: about a word space, so the mark never reads as part
/// of the label.
const MARK_GAP_EM: f64 = 0.5;

/// The space between a right-aligned header's mark and its label: from the
/// right edge of the drawn mark to the start of the label's text.
fn mark_to_label_gap(o: &Value) -> f64 {
    o["label_left"].as_f64().expect("label start") - edge(o, "mark", "right")
}

/// On a right-aligned (numeric) sortable header, Traffic REQUESTS at 1440 px,
/// the neutral hint shown on keyboard focus sits as far from the label as
/// the sorted mark does, at rest and focused, at the default text size and
/// with the text doubled, and that gap is half the header's em; both marks
/// stay inside the header cell, the label still ends on its figures' edge
/// and the header keeps one width. Positive control: the page ran at the
/// setup's root font size, and both marks are drawn clear of the label.
///
/// Mutation checks: shift `th.num .sort-btn::before` by `--sort-mark-room`
/// instead of its own width and the gap -> red at both sizes (the wider hint
/// sits closer to the label than the sorted mark); set `--sort-mark-gap` to `0.25em`
/// -> red (the gap is a quarter em).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_a_numeric_sort_header_keeps_one_mark_gap() {
    let mut gaps = Vec::new();
    for font_px in [16_u32, 32] {
        let preferences =
            serde_json::json!({ "webkit": { "webprefs": { "default_font_size": font_px } } });
        let out = browser::run_scenario_in_profile(
            &sort_scenario("sort-hint-box-numeric", "traffic"),
            &["--window-size=1440,900"],
            &preferences,
        )
        .result;
        let at = format!("1440 px, {font_px} px text");
        assert_eq!(out["inner_width"].as_u64(), Some(1440), "{at}: {out:#}");
        assert_eq!(
            out["root_font_px"].as_f64(),
            Some(f64::from(font_px)),
            "{at}: {out:#}"
        );
        for state in ["focused", "pressed_focused"] {
            assert_mark_inside_ring(&format!("{at} {state}"), &out[state], &out);
            assert_mark_inside_cell(&format!("{at} {state}"), &out[state], &out);
        }
        assert_numeric_label_on_figures_edge(&at, &out);
        for state in ["focused", "pressed", "pressed_focused"] {
            let o = &out[state];
            let want = MARK_GAP_EM * o["font_px"].as_f64().expect("header font size");
            let gap = mark_to_label_gap(o);
            assert!(
                (gap - want).abs() <= GAP_SLACK,
                "{at} {state}: the mark sits {gap} px from the label, want {want}: {out:#}"
            );
        }

        let hint = mark_to_label_gap(&out["focused"]);
        for state in ["pressed", "pressed_focused"] {
            gaps.push((at.clone(), state, hint, mark_to_label_gap(&out[state])));
        }
    }
    let uneven: Vec<_> = gaps
        .iter()
        .filter(|(_, _, hint, sorted)| (hint - sorted).abs() > GAP_SLACK)
        .collect();
    assert!(
        uneven.is_empty(),
        "(setup, sorted state, hint gap px, sorted gap px) that differ: {uneven:?}"
    );
}

/// A Traffic heading of two words, wrapped or not, keeps every line on its
/// figures' right edge, and its mark inside its focus ring and its cell and
/// half an em before the words on the mark's own line: closer to them than to
/// the heading on its left. By provider at 1024 px the button is wider than
/// the longest line of its label. The mark is not part of the heading's
/// spoken name. Control: at 1440 px each is one line.
///
/// Mutation checks: drop `text-align` from `.sort-btn` -> red at 720 px (the
/// shorter line is centered); place the numeric mark from the button's left
/// edge -> red at 1024 px (the mark is nearer the neighboring heading); drop
/// the marks' empty alternative text -> red (the mark is in the name).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_a_wrapped_sort_header_keeps_its_figures_edge() {
    const COLUMNS: [(&str, &str); 2] = [
        ("Estimated cost", "window.routectlSortColumn = 'cost';"),
        ("Cache read", "window.routectlSortColumn = 'cacheread';"),
    ];
    const SETUPS: [(u32, u32, usize); 4] =
        [(720, 16, 2), (1024, 16, 2), (1440, 16, 1), (1440, 32, 2)];
    let mut drifted = Vec::new();
    for (column, set_column) in COLUMNS {
        for (width, font_px, lines) in SETUPS {
            let mut scenario = sort_scenario("sort-hint-box-numeric", "traffic?group=provider");
            scenario.snippets = Box::leak(
                [&[set_column], scenario.snippets]
                    .concat()
                    .into_boxed_slice(),
            );
            let window = format!("--window-size={width},900");
            let preferences =
                serde_json::json!({ "webkit": { "webprefs": { "default_font_size": font_px } } });

            let out = browser::run_scenario_in_profile(&scenario, &[&window], &preferences).result;

            let setup = format!("{column}, {width} px, {font_px} px text");
            for state in ["rest", "focused", "pressed", "pressed_focused"] {
                let drawn = out[state]["line_rights"].as_array().map(Vec::len);
                assert_eq!(drawn, Some(lines), "{setup} {state}: {out:#}");
                assert_eq!(out[state]["name"], column, "{setup} {state}: {out:#}");
            }
            assert_numeric_label_on_figures_edge(&setup, &out);
            for state in ["focused", "pressed_focused"] {
                assert_mark_inside_ring(&format!("{setup} {state}"), &out[state], &out);
                assert_mark_inside_cell(&format!("{setup} {state}"), &out[state], &out);
            }
            for state in ["focused", "pressed", "pressed_focused"] {
                let o = &out[state];
                let own = edge(o, "mark_line", "left") - edge(o, "mark", "right");
                let neighbor = edge(o, "mark", "left")
                    - o["heading_before_right"]
                        .as_f64()
                        .expect("a heading before");
                eprintln!("MARK {setup} {state}: own {own:.1} px, neighbor {neighbor:.1} px");
                let want = MARK_GAP_EM * o["font_px"].as_f64().expect("header font size");
                if (own - want).abs() > GAP_SLACK || own >= neighbor {
                    drifted.push(format!(
                        "{setup} {state}: {own:.1} px from its text (want {want:.1}), \
                         {neighbor:.1} px from the heading before"
                    ));
                }
            }
        }
    }
    assert!(drifted.is_empty(), "{drifted:#?}");
}

// ---- source check: the sort registry and the sortable columns ---------------

use view_contract::{call_args, call_end, quoted_literal, split_args};

/// Table id -> sortable column ids, as the `mkTable` calls in `src` declare
/// them through `sortBy(<col>, '<id>', ...)` in their column list.
fn declared_sort_columns(src: &str) -> std::collections::BTreeMap<String, Vec<String>> {
    let mut out = std::collections::BTreeMap::new();
    for args in call_args(src, "mkTable") {
        let id =
            quoted_literal(args.first().map_or("", String::as_str)).expect("a literal table id");
        let cols: Vec<String> = call_args(args.get(2).map_or("", String::as_str), "sortBy")
            .iter()
            .map(|a| {
                let arg = a.get(1).map_or("", String::as_str);
                quoted_literal(arg)
                    .unwrap_or_else(|| panic!("{id}: sort column `{arg}` is not a literal"))
            })
            .collect();
        if !cols.is_empty() {
            out.insert(id, cols);
        }
    }
    out
}

/// The `var SORT_TABLES = { '<table>': ['<col>', ...], ... }` registry in `src`.
fn sort_registry(src: &str) -> std::collections::BTreeMap<String, Vec<String>> {
    let code = strip_js_comments(src);
    let at = code
        .find("var SORT_TABLES = {")
        .expect("the script declares `var SORT_TABLES = {`");
    let chars: Vec<char> = code[at..].chars().collect();
    let open = chars
        .iter()
        .position(|c| *c == '{')
        .expect("the registry body");
    let end = call_end(&chars, open);
    let mut out = std::collections::BTreeMap::new();
    for entry in split_args(&chars[open + 1..end - 1]) {
        let (key, list) = entry.split_once(':').expect("a `key: [...]` entry");
        let list: Vec<char> = list.trim().chars().collect();
        assert!(
            list.first() == Some(&'[') && list.last() == Some(&']'),
            "{entry}"
        );
        let cols = split_args(&list[1..list.len() - 1])
            .iter()
            .map(|c| quoted_literal(c).expect("a literal column id"))
            .collect();
        out.insert(quoted_literal(key).expect("a literal table id"), cols);
    }
    out
}

/// The address accepts a sort exactly for the columns a table draws as
/// sortable: a registered column no table sorts by, or a sortable column the
/// address would drop, is drift.
///
/// Mutation check: remove `'upstream'` from SORT_TABLES -> red.
#[test]
fn the_sort_registry_names_exactly_the_sortable_columns() {
    let script = script();

    let declared = declared_sort_columns(&script);

    assert!(
        declared.contains_key("config-models"),
        "positive control: the models table is sortable"
    );
    assert_eq!(sort_registry(&script), declared);
}

#[test]
fn the_sort_registry_scan_reports_drift() {
    let src = "var SORT_TABLES = {\n  't-a': ['x', 'y']\n};\n\
               var a = mkTable('t-a', 'A', [sortBy(C('x'), 'x', f), C('z')], {});\n\
               var b = mkTable('t-b', 'B', [C('x')]);";

    let declared = declared_sort_columns(src);
    let registry = sort_registry(src);

    assert_eq!(declared.len(), 1, "an unsorted table declares nothing");
    assert_eq!(declared["t-a"], ["x"]);
    assert_eq!(registry["t-a"], ["x", "y"]);
    assert_ne!(registry, declared);
}
