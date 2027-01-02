// The Now KPI tiles in a real headless Chrome: a bucket with no reported
// value draws as a gap, a reported 0 draws on the baseline; the timing tile
// leads with the p50; the cost tile and the provider cards draw one
// estimated cost figure; an empty ledger names the base URL.
// `include!`d into a child module of `page::tests` beside `browser`; the
// scenarios live in page_browser_tiles_driver.js, which serves a synthetic
// six-bucket series one bucket width apart.

use serde_json::{Value, json};

const TILES_DRIVER: &str = include_str!("page_browser_tiles_driver.js");

const TILES_BUDGET_MS: u64 = 60_000;

/// The sparkline viewBox: 120 wide, 24 tall, the lowest value drawn 2 above
/// the bottom edge.
const SPARK_WIDTH: f64 = 120.0;
const SPARK_BASELINE_Y: f64 = 22.0;

/// Six buckets across the full width put bucket `i` at `i * 24`.
const BUCKET_STEP_X: f64 = SPARK_WIDTH / 5.0;

fn run(name: &'static str) -> Vec<Value> {
    run_one(name)
        .as_array()
        .expect("one observation per round")
        .clone()
}

/// The one observation a single-shot scenario reports.
fn run_one(name: &'static str) -> Value {
    let scenario = browser::Scenario {
        name,
        hash: "now",
        snippets: &[TILES_DRIVER],
        budget_ms: TILES_BUDGET_MS,
    };
    browser::run_scenario(&scenario).result
}

/// The polylines of one series as `[[x, y], ...]` runs.
fn runs(spark: &Value, series: &str) -> Vec<Vec<(f64, f64)>> {
    spark[series]
        .as_array()
        .unwrap_or_else(|| panic!("series {series} in {spark:#}"))
        .iter()
        .map(|run| {
            run.as_array()
                .expect("a polyline's points")
                .iter()
                .map(|p| (p[0].as_f64().expect("x"), p[1].as_f64().expect("y")))
                .collect()
        })
        .collect()
}

fn xs(run: &[(f64, f64)]) -> Vec<f64> {
    run.iter().map(|p| p.0).collect()
}

fn bucket_xs(buckets: &[usize]) -> Vec<f64> {
    buckets.iter().map(|&i| i as f64 * BUCKET_STEP_X).collect()
}

/// One null TTFT bucket splits the line into the runs either side of it and
/// fills only under those runs, and stays out of the vertical scale, while the
/// same grid with every bucket present draws one line.
///
/// Mutation checks: bucketSamples coercing each value through num0 -> red (the
/// null bucket draws as 0 and the line stays one run); drawSegments plotting
/// an absent sample -> red; sparkSvg scaling over absent samples -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_tiles_a_null_ttft_bucket_breaks_the_sparkline() {
    let rounds = run("tiles-ttft-null-bucket");
    let (present, with_null) = (&rounds[0], &rounds[1]);

    let whole = runs(present, "a");
    assert_eq!(whole.len(), 1, "{present:#}");
    assert_eq!(xs(&whole[0]), bucket_xs(&[0, 1, 2, 3, 4, 5]), "{present:#}");

    let split = runs(with_null, "a");
    assert_eq!(split.len(), 2, "{with_null:#}");
    assert_eq!(xs(&split[0]), bucket_xs(&[0, 1]), "{with_null:#}");
    assert_eq!(xs(&split[1]), bucket_xs(&[3, 4, 5]), "{with_null:#}");
    assert_eq!(with_null["polygons"], 2, "{with_null:#}");
    assert_eq!(
        split[0][0].1, SPARK_BASELINE_Y,
        "the null is outside the scale, so the lowest present value is the baseline: {with_null:#}"
    );
}

/// A bucket that reported 0 is a measurement: it sits on the baseline inside
/// one unbroken line.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_tiles_a_zero_ttft_bucket_sits_on_the_baseline() {
    let rounds = run("tiles-ttft-zero-bucket");
    let spark = &rounds[0];

    let line = runs(spark, "a");
    assert_eq!(line.len(), 1, "{spark:#}");
    assert_eq!(xs(&line[0]), bucket_xs(&[0, 1, 2, 3, 4, 5]), "{spark:#}");
    assert_eq!(line[0][2].1, SPARK_BASELINE_Y, "{spark:#}");
    assert!(
        line[0]
            .iter()
            .enumerate()
            .all(|(i, p)| i == 2 || p.1 < SPARK_BASELINE_Y),
        "only the zero bucket is on the baseline: {spark:#}"
    );
}

/// The timing tile leads with the p50 time to first token, as Traffic does:
/// its title says p50, its headline is the totals' `ttft_p50_ms` where the
/// mean differs, its label's tooltip and spoken name carry the population
/// Traffic names, the line under the figure is the totals' p90, and its
/// sparkline rises with the buckets' p50 while their mean falls.
///
/// Mutation checks: ttftTile reading `t.ttft_avg_ms` for the headline -> red
/// (9.4 s); its sparkline reading `m.ttft_avg_ms` -> red (the line falls);
/// its note reading `t.ttft_p99_ms` -> red (61.0 s).
/// The p90 the timing scenario serves (8.1 s), as the tile's note draws it.
const TTFT_P90_LINE: &str = "p90 8.1 s";

#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_tiles_the_timing_tile_leads_with_the_p50() {
    let out = &run_one("tiles-ttft-p50");

    let labels = out["labels"].as_array().expect("labels");
    assert!(
        labels.contains(&json!("Time to first token (p50)")),
        "{out:#}"
    );
    assert!(
        !labels.contains(&json!("Time to first token (avg)")),
        "{out:#}"
    );
    assert_eq!(out["value"], "2.5 s", "{out:#}");
    assert_eq!(
        out["method_title"], "median over streamed successes",
        "{out:#}"
    );
    assert_eq!(
        out["label_name"].as_str().map(str::to_lowercase).as_deref(),
        Some("time to first token (p50) - median over streamed successes"),
        "{out:#}"
    );
    assert_eq!(out["sub"], TTFT_P90_LINE, "{out:#}");
    let line = runs(&out["spark"], "a");
    assert_eq!(line.len(), 1, "{out:#}");
    assert_eq!(xs(&line[0]), bucket_xs(&[0, 1, 2, 3, 4, 5]), "{out:#}");
    assert!(
        line[0].windows(2).all(|w| w[1].1 < w[0].1),
        "each later bucket's larger p50 draws higher: {out:#}"
    );
}

/// A bucket with no cache write reported draws no write point, beside a read
/// line that stays whole; with no bucket reporting a write there is no write
/// line at all.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_tiles_unreported_cache_write_buckets_draw_no_write_points() {
    let rounds = run("tiles-cache-write-absent");
    let (partial, none) = (&rounds[0], &rounds[1]);

    let read = runs(partial, "a");
    assert_eq!(read.len(), 1, "{partial:#}");
    assert_eq!(xs(&read[0]), bucket_xs(&[0, 1, 2, 3, 4, 5]), "{partial:#}");
    let write = runs(partial, "b");
    assert_eq!(write.len(), 2, "{partial:#}");
    assert_eq!(xs(&write[0]), bucket_xs(&[0, 1]), "{partial:#}");
    assert_eq!(xs(&write[1]), bucket_xs(&[4, 5]), "{partial:#}");

    assert_eq!(runs(none, "a").len(), 1, "{none:#}");
    assert!(runs(none, "b").is_empty(), "{none:#}");
}

/// The fixture's configured listener, as the config panel reports it.
const FIXTURE_BASE_URL: &str = "http://127.0.0.1:8787";

fn text<'a>(obs: &'a Value, key: &str) -> Option<&'a str> {
    obs[key].as_str()
}

/// What every view calls the cost figure, and the explanation that name
/// carries.
pub(super) const COST_LABEL: &str = "Estimated cost";
pub(super) const COST_METHOD: &str = "Estimated at API prices across all credential sources. \
                                      Actual charges may differ.";

/// Keyboard focus on a label or head shows `text` as a hint beside it, wholly
/// inside the window, with a focus ring and with nothing else on the page
/// moving; Escape and leaving the label each close it. `seen` is a driver's
/// `hintOnFocus`.
pub(super) fn assert_hint_on_focus(seen: &Value, text: &str, at: &str) {
    assert_eq!(seen["focused"], true, "{at}: {seen:#}");
    assert_eq!(seen["focus_visible"], true, "{at}: {seen:#}");
    assert_eq!(seen["outline"], "solid", "{at}: {seen:#}");
    assert_eq!(seen["before_focus"], false, "{at}: {seen:#}");
    assert_eq!(seen["shown"], true, "{at}: no hint on focus: {seen:#}");
    assert_eq!(seen["text"], text, "{at}: {seen:#}");
    assert_eq!(seen["lines_kept"], true, "{at}: {seen:#}");
    assert_eq!(seen["text_overflows"], false, "{at}: {seen:#}");
    assert_eq!(
        seen["sizes"]["before"], seen["sizes"]["focused"],
        "{at}: the hint moved the layout: {seen:#}"
    );
    let px = |part: &str, side: &str| seen[part][side].as_f64().expect("a box side");
    assert!(
        px("box", "right") - px("box", "left") > 0.0,
        "{at}: {seen:#}"
    );
    assert!(px("box", "left") >= 0.0, "{at}: {seen:#}");
    assert!(
        px("box", "right") <= px("window", "width"),
        "{at}: {seen:#}"
    );
    assert!(
        px("box", "bottom") <= px("window", "height"),
        "{at}: {seen:#}"
    );
    assert!(px("box", "top") >= px("window", "top"), "{at}: {seen:#}");
    assert_hint_beside(seen, at);
    assert_eq!(seen["after_escape"], false, "{at}: {seen:#}");
    assert_eq!(seen["shown_again"], true, "{at}: {seen:#}");
    assert_eq!(seen["after_blur"], false, "{at}: {seen:#}");
}

/// The drawn hint of `seen` is just above or just below its node.
pub(super) fn assert_hint_beside(seen: &Value, at: &str) {
    let px = |part: &str, side: &str| seen[part][side].as_f64().expect("a box side");
    let below = px("box", "top") - px("node_box", "bottom");
    let above = px("node_box", "top") - px("box", "bottom");
    assert!(
        (0.0..=HINT_REACH_PX).contains(&below) || (0.0..=HINT_REACH_PX).contains(&above),
        "{at}: the hint is not beside its label: {seen:#}"
    );
    assert!(
        px("box", "left") < px("node_box", "right") && px("box", "right") > px("node_box", "left"),
        "{at}: the hint is not beside its label: {seen:#}"
    );
}

/// The furthest a hint sits from its label: its gap, at doubled text too.
const HINT_REACH_PX: f64 = 12.0;

/// The metric's name on a view with no sort button on it: the label as shown,
/// its explanation on hover, in the accessible name and on keyboard focus.
pub(super) fn assert_cost_label(label: &Value, at: &str) {
    assert_cost_label_hint(label, None, at);
}

/// [`assert_cost_label`] where the label sits over the one figure that leaves
/// out `gap`: the hover and the focus hint name it on a line of its own. What
/// a screen reader is handed does not, in the text or on focus, since the
/// figure's own name says it: the focused label is the metric's name,
/// described by the explanation alone.
fn assert_cost_label_hint(label: &Value, gap: Option<&str>, at: &str) {
    let hint = cost_hint(gap);
    assert_eq!(label["shown"], COST_LABEL, "{at}: {label:#}");
    assert_eq!(label["title"], hint, "{at}: {label:#}");
    assert_eq!(
        label["name"],
        format!("{COST_LABEL} - {COST_METHOD}"),
        "{at}: {label:#}"
    );
    assert_eq!(label["trigger_name"], COST_LABEL, "{at}: {label:#}");
    assert_eq!(label["trigger_description"], COST_METHOD, "{at}: {label:#}");
    assert_hint_on_focus(&label["hint"], &hint, at);
}

/// The explanation of an estimated cost, then what its figure leaves out.
fn cost_hint(gap: Option<&str>) -> String {
    gap.map_or_else(
        || COST_METHOD.to_owned(),
        |gap| format!("{COST_METHOD}\n{gap}"),
    )
}

/// No figure carries a star and no note explains one, in visible or spoken
/// text or a title. Positive control: the same search finds each earlier
/// form planted alone in a copy of the view.
pub(super) fn assert_no_old_cost_mark(marks: &Value, at: &str) {
    let planted = marks["planted"].as_array().expect("planted controls");
    assert_eq!(planted.len(), 4, "{at}: {marks:#}");
    let found = marks["found"].as_array().expect("marks found").len();
    for (i, count) in planted.iter().enumerate() {
        assert_eq!(
            count.as_u64(),
            Some(found as u64 + 1),
            "{at}: positive control {i}: {marks:#}"
        );
    }
    assert_eq!(marks["found"], json!([]), "{at}: {marks:#}");
}

/// One row of the estimated-cost table every view is checked against: the
/// cost fields a metric set carries, the figure a sighted reader sees, the
/// name a screen reader is handed, and the hover title (what the figure
/// leaves out).
pub(super) struct CostRow {
    pub(super) name: &'static str,
    pub(super) metrics: Value,
    pub(super) shown: &'static str,
    pub(super) faint: bool,
    pub(super) spoken: &'static str,
    pub(super) title: Option<&'static str>,
}

/// A metric set's cost fields: each credential source's estimate, the missing
/// prices and the written tokens of unknown lifetime. The two single-channel
/// amounts of the wire hold figures no row shows, so a view reading either
/// draws a wrong one.
pub(super) fn cost_fields(
    sources: &[(&str, Option<f64>)],
    missing: &[(&str, &str, Option<&str>)],
    unknown_tokens: i64,
) -> Value {
    let missing: Vec<Value> = missing
        .iter()
        .map(|(model, dimension, key)| {
            json!({"model": model, "dimension": dimension, "config_key": key})
        })
        .collect();
    let mut dims: Vec<&str> = missing
        .iter()
        .filter_map(|p| p["dimension"].as_str())
        .collect();
    dims.sort_unstable();
    dims.dedup();
    let sources: serde_json::Map<String, Value> = sources
        .iter()
        .map(|(source, usd)| {
            let entry = json!({"requests": 1, "estimated_cost_usd": usd});
            ((*source).to_owned(), entry)
        })
        .collect();
    json!({
        "credential_sources": sources,
        "cost_usd": 7000.0,
        "equivalent_cost_usd": 900.0,
        "missing_prices": missing,
        "missing_price_dimensions": dims,
        "cache_write_unknown_tokens": unknown_tokens,
    })
}

/// The estimated-cost rows: each source alone and mixed, a source the page
/// has no name for, a source whose requests cost
/// nothing beside a priced one, every source costing nothing, managed-login traffic whose cache writes of unknown
/// lifetime have no price or that sits beside requests with no price at all,
/// a client-provided request with no price beside a priced one, nothing
/// priced, and no traffic.
pub(super) fn cost_rows() -> Vec<CostRow> {
    let unknown = crate::commands::usage::UNKNOWN_LIFETIME_LABEL;
    let passthrough = [(
        "pt-codex-sol",
        "input",
        Some("models.pt-codex-sol.pricing.input_per_mtok"),
    )];
    let priced = |name, sources: &[(&str, Option<f64>)], shown, spoken| CostRow {
        name,
        metrics: cost_fields(sources, &[], 0),
        shown,
        faint: false,
        spoken,
        title: None,
    };
    vec![
        priced(
            "configured credential only",
            &[("configured_credential", Some(12.5))],
            "$12.50",
            "$12.50",
        ),
        priced(
            "managed login only",
            &[("managed_login", Some(40.25))],
            "$40.25",
            "$40.25",
        ),
        priced(
            "client-provided only",
            &[("client_provided", Some(4.0))],
            "$4.00",
            "$4.00",
        ),
        priced("unknown only", &[("unknown", Some(8.0))], "$8.00", "$8.00"),
        priced(
            "every source",
            &[
                ("managed_login", Some(1.0)),
                ("configured_credential", Some(18.0)),
                ("client_provided", Some(4.0)),
                ("unknown", Some(8.0)),
            ],
            "$31.00",
            "$31.00",
        ),
        priced(
            "a source the page has no name for",
            &[
                ("configured_credential", Some(2.0)),
                ("later_source", Some(16.0)),
            ],
            "$18.00",
            "$18.00",
        ),
        priced(
            "a client-provided request that used nothing",
            &[
                ("configured_credential", Some(3.0)),
                ("client_provided", Some(0.0)),
            ],
            "$3.00",
            "$3.00",
        ),
        CostRow {
            name: "usage that cost nothing",
            metrics: cost_fields(
                &[
                    ("configured_credential", Some(0.0)),
                    ("managed_login", Some(0.0)),
                ],
                &[],
                0,
            ),
            shown: "$0.00",
            faint: true,
            spoken: "$0.00",
            title: None,
        },
        CostRow {
            name: "managed login with unknown-lifetime writes",
            metrics: cost_fields(
                &[("managed_login", Some(617.54))],
                &[("opus", unknown, None)],
                501_100,
            ),
            shown: "$617.54",
            faint: false,
            spoken: "$617.54 (leaves out 501.1K cache-write tokens of unknown \
                     lifetime (no price))",
            title: Some("leaves out 501.1K cache-write tokens of unknown lifetime (no price)"),
        },
        CostRow {
            name: "managed login with unpriced requests",
            metrics: cost_fields(&[("managed_login", Some(13.21))], &passthrough, 0),
            shown: "$13.21",
            faint: false,
            spoken: "$13.21 (leaves out pt-codex-sol requests (no price))",
            title: Some("leaves out pt-codex-sol requests (no price)"),
        },
        CostRow {
            name: "configured credential beside an unpriced client-provided one",
            metrics: cost_fields(
                &[
                    ("configured_credential", Some(2.5)),
                    ("client_provided", None),
                ],
                &passthrough,
                0,
            ),
            shown: "$2.50",
            faint: false,
            spoken: "$2.50 (leaves out pt-codex-sol requests (no price))",
            title: Some("leaves out pt-codex-sol requests (no price)"),
        },
        CostRow {
            name: "nothing priced",
            metrics: cost_fields(&[("managed_login", None)], &passthrough, 0),
            shown: "-",
            faint: true,
            spoken: "- (leaves out pt-codex-sol requests (no price))",
            title: Some("leaves out pt-codex-sol requests (no price)"),
        },
        CostRow {
            name: "no traffic",
            metrics: cost_fields(&[], &[], 0),
            shown: "-",
            faint: true,
            spoken: "-",
            title: None,
        },
    ]
}

/// The words a view shows with a figure that leaves something out: beside
/// dollars, and where nothing had a price.
const PRICE_NOTES: [&str; 2] = ["some prices missing", "no price"];

impl CostRow {
    /// The word this row's figure stands over, empty for one that is whole.
    fn note(&self) -> &'static str {
        match (self.title, self.shown) {
            (None, _) => "",
            (Some(_), "-") => PRICE_NOTES[1],
            (Some(_), _) => PRICE_NOTES[0],
        }
    }

    /// `text`, what is drawn around the figure, holds this row's word and not
    /// the other one.
    pub(super) fn assert_note(&self, text: &str, seen: &Value) {
        for word in PRICE_NOTES {
            assert_eq!(
                text.contains(word),
                self.note() == word,
                "{}: `{word}`: {seen:#}",
                self.name
            );
        }
    }
}

/// The rows as the drivers read them: `[{name, metrics}]`.
pub(super) fn cost_rows_json() -> Value {
    cost_rows()
        .iter()
        .map(|r| json!({"name": r.name, "metrics": r.metrics}))
        .collect()
}

/// One figure as a driver saw it (`costFigureSeen`), checked against `row`.
pub(super) fn assert_cost_figure(seen: &Value, row: &CostRow, at: &str) {
    let name = row.name;
    assert_eq!(seen["shown"], row.shown, "{name} on {at}: {seen:#}");
    assert_eq!(seen["faint"], row.faint, "{name} on {at}: {seen:#}");
    assert_eq!(seen["name"], row.spoken, "{name} on {at}: {seen:#}");
    assert_eq!(
        seen["title"].as_str(),
        row.title,
        "{name} on {at}: {seen:#}"
    );
}

/// A run of `scenario` on `hash` with the cost rows set on the page first.
pub(super) fn cost_scenario(
    name: &'static str,
    hash: &'static str,
    driver: &'static str,
    budget_ms: u64,
) -> Value {
    let set = format!("window.routectlCostRows = {};\n", cost_rows_json());
    let snippets: &'static [&'static str] =
        Box::leak(vec![&*Box::leak(set.into_boxed_str()), driver].into_boxed_slice());
    browser::run_scenario(&browser::Scenario {
        name,
        hash,
        snippets,
        budget_ms,
    })
    .result
}

/// Now draws every cost as one estimated figure, on the tile and on each
/// provider card alike: every credential source's estimate added up, a faint
/// dash when nothing was priced, and what it leaves out for want of a price
/// on hover and in the spoken name, never as a word in its place. Whatever
/// the sources, the tile's label carries the one explanation, and with it, on
/// hover and on keyboard focus, what the tile's figure leaves out; no star or
/// note is left anywhere on Now. A dollar figure that leaves something out
/// shows "some prices missing" under it, a dash that does "no price", and no
/// other figure shows either. A
/// card draws no label: its figure has the explanation on hover, before what
/// it leaves out, and its
/// button is described by the tile's, and nothing on the card's face says it.
/// The visible word is not spoken: the figure's own hidden text already says
/// what is left out, so a card is named by its label, that figure and its
/// facts alone.
///
/// Mutation checks: estimatedCost summing `cost_usd` and
/// `equivalent_cost_usd` -> red (configured credential only); the hover
/// title dropped -> red (unknown-lifetime row); a star appended to the
/// figure -> red; drop pricesMissingNote in costTile or provCardShell ->
/// red; `tabIndex` dropped in hintLabel -> red (no keyboard stop); the
/// `aria-describedby` dropped in provCardShell -> red; one word for both in
/// pricesMissingNote -> red; `aria-hidden` dropped there -> red; the gap left out of
/// costTile's label -> red; the gap added to the label's hidden text -> red;
/// `aria-labelledby` or `aria-describedby` dropped in hintLabel -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_tiles_cost_is_one_estimated_figure_on_the_tile_and_cards() {
    let rows = cost_rows();

    let out = cost_scenario(
        "tiles-cost-figure",
        "now",
        TILES_DRIVER,
        TILES_BUDGET_MS * 2,
    );

    let rounds = out.as_array().expect("one observation per row");
    assert_eq!(rounds.len(), rows.len(), "{out:#}");
    for (row, obs) in rows.iter().zip(rounds) {
        assert_cost_figure(&obs["tile"], row, "the tile");
        let cards = obs["cards"].as_array().expect("cards");
        assert!(
            cards.len() >= 2,
            "the aggregate and a provider card: {obs:#}"
        );
        for card in cards {
            assert_eq!(
                card["cost"]["title"],
                cost_hint(row.title),
                "{}: {card:#}",
                row.name
            );
            let mut figure = card["cost"].clone();
            figure["title"] = json!(row.title);
            assert_cost_figure(&figure, row, card["id"].as_str().unwrap_or("a card"));
            assert_eq!(card["enabled"], true, "{}: {card:#}", row.name);
            assert_eq!(
                card["described"],
                format!("{COST_LABEL} - {COST_METHOD}"),
                "{}: {card:#}",
                row.name
            );
            let face = text(card, "shown").expect("the card's face");
            assert!(!face.contains("API prices"), "{}: {card:#}", row.name);
            row.assert_note(face, card);
            let said = [text(card, "label"), Some(row.spoken), text(card, "facts")]
                .map(|part| part.expect("a part of the card's name"))
                .join(" ");
            assert_eq!(card["name"], said, "{}: {card:#}", row.name);
        }
        assert_cost_label_hint(&obs["label"], row.title, row.name);
        assert_eq!(text(obs, "sub"), Some(row.note()), "{}: {obs:#}", row.name);
        assert_eq!(obs["sub_name"], "", "{}: {obs:#}", row.name);
        assert_no_old_cost_mark(&obs["old_marks"], row.name);
        for word in ["partial", "subscription", "unpriced"] {
            assert!(
                !obs.to_string().contains(word),
                "{}: `{word}` in {obs:#}",
                row.name
            );
        }
    }
}

/// Now over a ledger holding all four credential sources under one provider
/// name, read by the route in day-wide buckets: the tile and the provider's
/// card each hold every priced dollar once.
///
/// Mutation check: `unknown` left out of the sum -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_tiles_cost_holds_every_credential_source_once() {
    let answer = super::browser_traffic::sourced_answer(
        super::browser_traffic::FOUR_SOURCES,
        "provider",
        true,
    );
    let set = format!("window.routectlCostAnswer = {answer};");
    let snippets: &'static [&'static str] =
        Box::leak(vec![&*Box::leak(set.into_boxed_str()), TILES_DRIVER].into_boxed_slice());

    let out = browser::run_scenario(&browser::Scenario {
        name: "tiles-cost-answer",
        hash: "now?range=all",
        snippets,
        budget_ms: TILES_BUDGET_MS,
    })
    .result;

    assert_eq!(out["tile"]["shown"], "$31.00", "{out:#}");
    let cards: Vec<&Value> = out["cards"]
        .as_array()
        .expect("cards")
        .iter()
        .map(|card| &card["cost"]["shown"])
        .collect();
    assert_eq!(cards, ["$31.00", "$31.00"], "all, then the one provider");
    assert_no_old_cost_mark(&out["old_marks"], "every source");
}

/// With nothing ever routed (the series answer's `earliest_ms` null), Now
/// says "No requests yet" and names the configured listener as the base URL,
/// in a focusable code element under the label "Base URL", drawn to keep
/// its text as written.
///
/// Mutation checks: ledgerIsEmpty returning false -> red (the window's empty
/// state is drawn); clientBaseAddress reading another field -> red; author
/// the label in lowercase -> red; drop `white-space: pre-wrap` from
/// `.code-inline` -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_tiles_an_empty_ledger_names_the_base_url() {
    let obs = &browser::run_scenario(&browser::Scenario {
        name: "tiles-first-run",
        hash: "now",
        snippets: &[TILES_DRIVER],
        budget_ms: TILES_BUDGET_MS,
    })
    .result;

    assert_eq!(text(obs, "title"), Some("No requests yet"), "{obs:#}");
    assert_eq!(
        text(obs, "body"),
        Some("Point a client at this base URL; its requests show up here."),
        "{obs:#}"
    );
    assert_eq!(obs["facts"], 0, "no chips repeat the strip: {obs:#}");
    assert_eq!(text(obs, "base_url"), Some(FIXTURE_BASE_URL), "{obs:#}");
    assert_eq!(text(obs, "base_url_label"), Some("Base URL"), "{obs:#}");
    assert_eq!(obs["base_url_focusable"], true, "{obs:#}");
    assert_eq!(
        text(obs, "base_url_white_space"),
        Some("pre-wrap"),
        "{obs:#}"
    );
}

/// The control: a window with no traffic over a ledger that has some (the
/// series answer's `earliest_ms` set) keeps the window's own empty state and
/// names no base URL.
///
/// Mutation check: ledgerIsEmpty returning true -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_tiles_an_empty_window_over_a_used_ledger_is_not_first_run() {
    let obs = &browser::run_scenario(&browser::Scenario {
        name: "tiles-empty-window",
        hash: "now",
        snippets: &[TILES_DRIVER],
        budget_ms: TILES_BUDGET_MS,
    })
    .result;

    assert_eq!(
        text(obs, "title"),
        Some("No requests in this window"),
        "{obs:#}"
    );
    assert_eq!(obs["facts"], 0, "no chips repeat the strip: {obs:#}");
    assert!(obs["base_url"].is_null(), "{obs:#}");
}

/// The cache-hit row table the CLI's `cache_hit_text` is pinned by.
const CACHE_HIT_ROWS: &str = include_str!("../../../tests/fixtures/cache_hit_rows.json");

/// Virtual time for one series answer per table row at the 5 s cadence.
const CACHE_HIT_BUDGET_MS: u64 = 180_000;

/// Every row of the shared table, served as the window's cache-hit share,
/// reads on the Now tile as the row's text: the tile and the CLI print one
/// rule.
///
/// Mutation checks: cacheHitTile back on `hit.toFixed(1)` -> red (99.96 reads
/// "100.0%"); cacheHitText rounding above 99 instead of flooring -> red;
/// cacheHitText keeping a decimal at exactly 100 -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_tiles_cache_hit_tile_shows_each_row_of_the_shared_table() {
    let rows: Vec<Value> = serde_json::from_str(CACHE_HIT_ROWS).expect("cache hit rows parse");
    let set_rows = format!("window.routectlCacheHitRows = {CACHE_HIT_ROWS};");
    let snippets: &'static [&'static str] =
        Box::leak(vec![&*Box::leak(set_rows.into_boxed_str()), TILES_DRIVER].into_boxed_slice());

    let shown = browser::run_scenario(&browser::Scenario {
        name: "tiles-cache-hit-rows",
        hash: "now",
        snippets,
        budget_ms: CACHE_HIT_BUDGET_MS,
    })
    .result;
    let shown = shown.as_array().expect("one reading per row");

    assert_eq!(shown.len(), rows.len(), "{shown:#?}");
    for (i, (row, reading)) in rows.iter().zip(shown).enumerate() {
        assert_eq!(reading["row"], i, "served in table order: {reading:#}");
        assert_eq!(reading["text"], row["text"], "cache_hit_pct {}", row["pct"]);
    }
}

/// The tile's label shows its explanation on keyboard focus at every
/// supported width and at doubled text, inside the window and with nothing
/// moving, with a model name wider than the hint wrapped inside it.
///
/// Mutation checks: draw the hint in flow (`position: static` on `.focus-hint`) ->
/// red (it is not beside its label); drop its `overflow-wrap` -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_tiles_the_cost_label_shows_its_hint_at_every_size() {
    let long_name = "long_model_name_".repeat(5);
    let set = format!(
        "window.routectlCostRounds = {};\n",
        json!([{
            "totals": cost_fields(
                &[("configured_credential", Some(12.5))],
                &[(&long_name, "input", None)],
                0,
            ),
            "groups": [cost_rows()[1].metrics],
        }])
    );
    let gap = format!("leaves out {long_name} requests (no price)");
    let snippets: &'static [&'static str] =
        Box::leak(vec![&*Box::leak(set.into_boxed_str()), TILES_DRIVER].into_boxed_slice());
    for (width, font_px) in [(720_u32, 16_u32), (1024, 16), (1440, 16), (1440, 32)] {
        let window = format!("--window-size={width},900");
        let preferences = json!({ "webkit": { "webprefs": { "default_font_size": font_px } } });
        let out = browser::run_scenario_in_profile(
            &browser::Scenario {
                name: "tiles-cost-rounds",
                hash: "now",
                snippets,
                budget_ms: TILES_BUDGET_MS,
            },
            &[&window],
            &preferences,
        )
        .result;
        let at = format!("{width} px, {font_px} px text");
        assert_cost_label_hint(&out[0]["label"], Some(&gap), &at);
    }
}

/// The line under each Now tile is data, or nothing, never a sentence about
/// method: fallback names its count and the total, a count of zero included,
/// the timing tile its p90 only when one was observed, and the cache hit tile
/// says "no cache hits yet" only at zero (the share's method is the label's
/// tooltip). The provider row's hint is "Click to scope" and each card's
/// facts end at the share. Each conditional line is read in both forms.
///
/// Mutation checks: fallbackTile leaving the line empty at zero -> red
/// (round 2); ttftTile drawing `p90 -` -> red (round 2); cacheHitTile
/// writing the method under the figure -> red (round 2); provCardShell
/// appending "of traffic" -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_tiles_lines_under_the_figures_are_data_or_nothing() {
    let rounds = run("tiles-sub-lines");
    let (shown, hidden) = (&rounds[0], &rounds[1]);
    let line = |round: &Value, tile: &str| {
        round["tiles"][tile]
            .as_str()
            .unwrap_or_else(|| panic!("a `{tile}` tile: {round:#}"))
            .to_owned()
    };

    assert_eq!(
        line(shown, "Served by fallback"),
        "3 of 40 req",
        "{shown:#}"
    );
    assert_eq!(
        line(hidden, "Served by fallback"),
        "0 of 40 req",
        "{hidden:#}"
    );
    assert_eq!(
        line(shown, "Time to first token (p50)"),
        "p90 900 ms",
        "{shown:#}"
    );
    assert_eq!(line(hidden, "Time to first token (p50)"), "", "{hidden:#}");
    assert_eq!(line(shown, "Cache hit"), "no cache hits yet", "{shown:#}");
    assert_eq!(line(hidden, "Cache hit"), "", "{hidden:#}");
    let method = "Reported hits and misses, weighted by prompt tokens.";
    assert_eq!(shown["cache_hit"]["title"], method, "{shown:#}");
    assert_eq!(
        shown["cache_hit"]["spoken"]
            .as_str()
            .map(str::to_lowercase)
            .as_deref(),
        Some(format!("cache hit - {method}").to_lowercase().as_str()),
        "{shown:#}"
    );
    assert!(
        line(shown, "Busiest hour").ends_with('%'),
        "the busiest line ends at its share: {shown:#}"
    );
    for round in [shown, hidden] {
        assert_eq!(round["providers"]["hint"], "Click to scope", "{round:#}");
        let facts = round["providers"]["facts"].as_array().expect("card facts");
        assert!(
            !facts.is_empty(),
            "positive control: cards drawn: {round:#}"
        );
        for fact in facts {
            let fact = fact.as_str().expect("a fact");
            assert!(
                fact.ends_with('%') || fact.ends_with("show all") || fact.ends_with("hide"),
                "{fact}"
            );
            assert!(!fact.contains("of traffic"), "{fact}");
        }
    }
}

/// The fallback tile names its count and total over the current scope and
/// range, to the eye and to a screen reader: zero of many, some, and zero
/// where every request was cancelled. A range with no request draws no tile,
/// so neither `0%` nor `0 of 0`.
///
/// Mutation checks: fallbackTile leaving the line empty at zero -> red;
/// fallbackTile dividing by `t.ok` -> red (all cancelled).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_tiles_the_fallback_count_follows_the_scope_and_the_range() {
    let out = run_one("tiles-fallback-scope");

    for (step, share, count) in [
        ("today", "0%", "0 of 100 req"),
        ("today_scoped", "15%", "15 of 100 req"),
        ("last24h_scoped", "0%", "0 of 2 req"),
    ] {
        let seen = &out[step];
        assert_eq!(text(seen, "value"), Some(share), "{step}: {out:#}");
        assert_eq!(text(seen, "sub"), Some(count), "{step}: {out:#}");
        let spoken = text(seen, "spoken").expect("the tile's spoken text");
        assert!(
            spoken.contains(share) && spoken.contains(count),
            "{step}: {out:#}"
        );
    }
    assert_eq!(
        text(&out["last24h_scoped"], "requests_sub"),
        Some("2 cancelled"),
        "{out:#}"
    );
    assert_eq!(
        text(&out["week_scoped"], "empty_title"),
        Some("No requests in this window"),
        "{out:#}"
    );
    let empty = text(&out["week_scoped"], "body").expect("the view's text");
    assert!(
        !empty.contains("Served by fallback") && !empty.contains("0 of 0"),
        "{out:#}"
    );
}

/// The tile grid as drawn in a window `width` px wide at a `font_px`
/// default text size.
fn grid_rows_at(width: u32, font_px: u32) -> Value {
    let scenario = browser::Scenario {
        name: "tiles-grid-rows",
        hash: "now",
        snippets: &[TILES_DRIVER],
        budget_ms: TILES_BUDGET_MS,
    };
    let window = format!("--window-size={width},900");
    let preferences = json!({ "webkit": { "webprefs": { "default_font_size": font_px } } });
    browser::run_scenario_in_profile(&scenario, &[&window], &preferences).result
}

/// The distinct values of `edge` over the tiles, to the pixel.
fn distinct_edges(tiles: &[Value], edge: &str) -> Vec<i64> {
    let mut edges: Vec<i64> = tiles
        .iter()
        .map(|t| t[edge].as_f64().expect("a tile edge").round() as i64)
        .collect();
    edges.sort_unstable();
    edges.dedup();
    edges
}

/// The eight tiles fill whole rows at every supported size: four columns
/// at 1440 and 1024 px, two at 720 px and at 1440 px with 200% text, so no
/// cell is left showing the grid's hairline colour, which reads as a tile
/// that never loaded. The last column reaches the grid's right edge.
///
/// Mutation check: put back the track minimum without `round(up, ...)` in
/// `.kpigrid` -> red (three columns and an empty ninth cell at 720 px and at
/// 200% text).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_tiles_eight_tiles_fill_whole_rows() {
    for (width, font_px, columns) in [
        (1440_u32, 16_u32, 4_usize),
        (1024, 16, 4),
        (720, 16, 2),
        (1440, 32, 2),
    ] {
        let out = grid_rows_at(width, font_px);
        let at = format!("{width} px at {font_px} px text");
        assert_eq!(out["inner_width"].as_u64(), Some(u64::from(width)), "{at}");
        assert_eq!(
            out["root_font_px"].as_f64(),
            Some(f64::from(font_px)),
            "{at}: the profile's font size did not apply"
        );
        let tiles = out["tiles"].as_array().expect("the tiles");
        assert_eq!(tiles.len(), 8, "{at}: {out:#}");
        let lefts = distinct_edges(tiles, "left");
        let tops = distinct_edges(tiles, "top");
        assert_eq!(lefts.len(), columns, "{at}: {out:#}");
        assert_eq!(
            lefts.len() * tops.len(),
            tiles.len(),
            "{at}: a row is not full: {out:#}"
        );
        let grid_right = out["grid"]["right"]
            .as_f64()
            .expect("the grid's right edge");
        let rights = distinct_edges(tiles, "right");
        assert_eq!(rights.len(), columns, "{at}: {out:#}");
        let last = *rights.last().expect("a right edge") as f64;
        assert!(
            (last - grid_right).abs() <= 1.0,
            "{at}: the last column stops short of the grid: {out:#}"
        );
    }
}

/// Over a grid of day-wide buckets the busiest tile names its day as the
/// page dates a day elsewhere, the day of the month and the month's short
/// name, never in the browser's locale date form.
///
/// Mutation check: return `d.toLocaleDateString()` from bucketLabel again ->
/// red (`3/4/2026` in the test browser's locale).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_tiles_the_busiest_day_reads_as_day_and_month() {
    assert_eq!(run_one("tiles-busiest-day"), "4 Mar");
}

/// A disconnect before a model was picked, as `outcomes_series` takes it.
const UNDISPATCHED: &str = "client_disconnect before a model";

/// The bucketed answer the Now tiles read, over a ledger whose requests ended
/// as `outcomes` says.
fn outcomes_series(outcomes: &[&str]) -> Value {
    let ids: Vec<String> = (0..outcomes.len()).map(|i| format!("req-{i}")).collect();
    let seeds: Vec<crate::handlers::status::query::fixture::Seed<'_>> = ids
        .iter()
        .zip(outcomes)
        .map(|(id, outcome)| {
            let has_model = *outcome != UNDISPATCHED;
            (
                id.as_str(),
                1,
                "fast",
                has_model.then_some("sonnet"),
                has_model.then_some("anthropic"),
                None,
                if has_model {
                    *outcome
                } else {
                    "client_disconnect"
                },
                (*outcome == "upstream_error").then_some("rate-limited"),
            )
        })
        .collect();
    super::browser_traffic::served_answer(
        crate::handlers::status::panel_fixtures::fixture_config(),
        &seeds,
        &json!({"window": "today", "group_by": "provider", "bucket": "hour"}),
    )
}

/// The Requests tile counts every arrival. Under it, one line each: the
/// failures, in the failure color, or "no errors" once something succeeded and
/// every request was sent;
/// then the requests never sent, the disconnects and the cancellations, each
/// only when there were any, the first in the failure color and the others in the
/// plain color of a note, a disconnect counted once whether or not a model had
/// been picked. A window in which nothing
/// succeeded or failed has only those lines, never "no errors". The windows follow one another by refresh.
///
/// Mutation checks: requestsNote testing `t.requests` for `t.ok` -> red (the
/// last windows read "no errors"); requestsNote leaving out `not_sent_total` ->
/// red ("no errors" beside "1 not sent"); drop `phrase` -> red ("1 errors");
/// requestsLines leaving out earlyEndingLines -> red; earlyEndings adding
/// `client_disconnect_pre_dispatch` -> red (3 for 2); its Not sent entry moved
/// last -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_tiles_requests_count_failures_and_early_endings_apart() {
    let cases: [(&[&str], &[&str]); 14] = [
        (&["ok", "ok"], &["no errors"]),
        (
            &["upstream_error", "cancelled", "cancelled"],
            &["1 error", "2 cancelled"],
        ),
        (&["upstream_error", "upstream_error"], &["2 errors"]),
        (
            &["ok", "cancelled", "client_disconnect", UNDISPATCHED],
            &["no errors", "2 disconnected", "1 cancelled"],
        ),
        (
            &["cancelled", "cancelled", UNDISPATCHED],
            &["1 disconnected", "2 cancelled"],
        ),
        (&["cancelled"], &["1 cancelled"]),
        (&["gate_blocked", "gate_blocked"], &["2 not sent"]),
        (&["ok", "gate_blocked"], &["1 not sent"]),
        (
            &[
                "upstream_error",
                "client_disconnect",
                "cancelled",
                "gate_blocked",
            ],
            &["1 error", "1 not sent", "1 disconnected", "1 cancelled"],
        ),
        (
            &["ok", "client_disconnect", "cancelled", "gate_blocked"],
            &["1 not sent", "1 disconnected", "1 cancelled"],
        ),
        (
            &["upstream_error", "client_disconnect", "cancelled"],
            &["1 error", "1 disconnected", "1 cancelled"],
        ),
        (
            &["upstream_error", "cancelled", "gate_blocked"],
            &["1 error", "1 not sent", "1 cancelled"],
        ),
        (
            &["upstream_error", "client_disconnect", "gate_blocked"],
            &["1 error", "1 not sent", "1 disconnected"],
        ),
        (&["ok"], &["no errors"]),
    ];
    let answers: Vec<Value> = cases.iter().map(|c| outcomes_series(c.0)).collect();
    let set = format!("window.routectlRequestAnswers = {};", json!(answers));
    let snippets: &'static [&'static str] =
        Box::leak(vec![&*Box::leak(set.into_boxed_str()), TILES_DRIVER].into_boxed_slice());

    let out = browser::run_scenario(&browser::Scenario {
        name: "tiles-requests-line",
        hash: "now",
        snippets,
        budget_ms: TILES_BUDGET_MS * 2,
    })
    .result;

    let rounds = out.as_array().expect("one observation per window");
    assert_eq!(rounds.len(), cases.len(), "{out:#}");
    for ((outcomes, want), seen) in cases.iter().zip(rounds) {
        assert_eq!(seen["value"], outcomes.len().to_string(), "{outcomes:?}");
        let lines = seen["lines"].as_array().expect("lines");
        let texts: Vec<&str> = lines
            .iter()
            .map(|l| l["text"].as_str().expect("a line's text"))
            .collect();
        assert_eq!(texts, *want, "{outcomes:?}: {seen:#}");
        assert!(
            lines.is_sorted_by(|a, b| a["top"].as_f64() < b["top"].as_f64()),
            "one per line: {outcomes:?}: {seen:#}"
        );
        for (line, text) in lines.iter().zip(&texts) {
            let failing =
                (text.contains("error") && *text != "no errors") || text.ends_with("not sent");
            assert_eq!(line["failing"], failing, "{outcomes:?}: {seen:#}");
            assert_eq!(
                line["color"] == seen["note_color"],
                !failing,
                "{outcomes:?}: {seen:#}"
            );
        }
    }
}

/// With long counts, every line under the Requests figure stays whole inside
/// its tile at every supported size, and the page never scrolls sideways.
///
/// Mutation check: append NOT_SENT_MEANING to the word in earlyEndings -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_tiles_long_left_out_counts_stay_inside_the_requests_tile() {
    let mut answer = outcomes_series(&["ok"]);
    let totals = &mut answer["data"]["totals"];
    for count in [
        "requests",
        "errors",
        "client_disconnect_total",
        "cancelled_total",
        "not_sent_total",
    ] {
        totals[count] = json!(888_888_888);
    }
    let set = format!("window.routectlRequestAnswers = {};", json!([answer]));
    let snippets: &'static [&'static str] =
        Box::leak(vec![&*Box::leak(set.into_boxed_str()), TILES_DRIVER].into_boxed_slice());
    for (width, font_px) in [(720_u32, 16_u32), (1024, 16), (1440, 16), (1440, 32)] {
        let scenario = browser::Scenario {
            name: "tiles-requests-line",
            hash: "now",
            snippets,
            budget_ms: TILES_BUDGET_MS,
        };
        let window = format!("--window-size={width},900");
        let preferences = json!({ "webkit": { "webprefs": { "default_font_size": font_px } } });

        let out = browser::run_scenario_in_profile(&scenario, &[&window], &preferences).result;

        let at = format!("{width} px at {font_px} px text");
        let seen = &out[0];
        assert_eq!(seen["inner_width"], width, "{at}: {seen:#}");
        assert_eq!(
            seen["root_font_px"].as_f64(),
            Some(f64::from(font_px)),
            "{at}: {seen:#}"
        );
        assert_eq!(seen["page_scrolls_sideways"], false, "{at}: {seen:#}");
        let lines = seen["lines"].as_array().expect("lines");
        assert_eq!(lines.len(), 4, "{at}: {seen:#}");
        for line in lines {
            assert_eq!(line["in_tile"], true, "{at}: {seen:#}");
        }
        assert_eq!(lines[1]["text"], "888.9M not sent", "{at}: {seen:#}");
    }
}

/// What the page says "not sent" means.
pub(super) const NOT_SENT_MEANING: &str = "the request was not sent to a provider: routectl held it back, refused it or could not prepare it";

/// `label`, a driver's `metricLabel`, reads as `name` and carries what "not
/// sent" means: on hover, in the text a screen reader passes, as the
/// description of the focused node, and drawn beside it on keyboard focus.
pub(super) fn assert_not_sent_label(label: &Value, name: &str, at: &str) {
    assert_eq!(label["shown"], name, "{at}: {label:#}");
    assert_eq!(label["title"], NOT_SENT_MEANING, "{at}: {label:#}");
    assert_eq!(
        label["name"],
        format!("{name} - {NOT_SENT_MEANING}"),
        "{at}: {label:#}"
    );
    assert_eq!(label["trigger_name"], name, "{at}: {label:#}");
    assert_eq!(
        label["trigger_description"], NOT_SENT_MEANING,
        "{at}: {label:#}"
    );
    assert_hint_on_focus(&label["hint"], NOT_SENT_MEANING, at);
}

/// The hint moves nothing: every box is where it is with the text alone.
pub(super) fn assert_boxes_unmoved(boxes: &Value, at: &str) {
    assert!(
        boxes["drawn"].as_array().is_some_and(|b| b.len() > 1),
        "{at}: {boxes:#}"
    );
    assert_eq!(boxes["drawn"], boxes["plain"], "{at}");
}

fn request_answers_scenario(name: &'static str, answers: &Value) -> browser::Scenario {
    let set = format!("window.routectlRequestAnswers = {answers};");
    browser::Scenario {
        name,
        hash: "now",
        snippets: Box::leak(
            vec![&*Box::leak(set.into_boxed_str()), TILES_DRIVER].into_boxed_slice(),
        ),
        budget_ms: TILES_BUDGET_MS,
    }
}

/// The "not sent" line under the Requests figure is the tile's one keyboard
/// stop and explains itself there as on hover, at every supported size, on one
/// line and with nothing in the grid placed differently than by plain text.
///
/// Mutation checks: requestsLines passing no id prefix -> red (no stop);
/// `aria-describedby` dropped in hintLabel -> red; `.hint-label` given
/// `padding` and `display: inline-block` -> red (boxes move).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_tiles_the_not_sent_line_shows_its_hint_at_every_size() {
    let answer = outcomes_series(&[
        "upstream_error",
        "client_disconnect",
        "cancelled",
        "gate_blocked",
    ]);
    let scenario = request_answers_scenario("tiles-not-sent-hint", &json!([answer]));
    for (width, font_px) in [(720_u32, 16_u32), (1024, 16), (1440, 16), (1440, 32)] {
        let window = format!("--window-size={width},900");
        let preferences = json!({ "webkit": { "webprefs": { "default_font_size": font_px } } });

        let out = browser::run_scenario_in_profile(&scenario, &[&window], &preferences).result;

        let at = format!("{width} px, {font_px} px text");
        let seen = &out[0];
        assert_eq!(
            seen["stops"].as_array().map(Vec::len),
            Some(1),
            "{at}: {seen:#}"
        );
        assert_not_sent_label(&seen["label"], "1 not sent", &at);
        let lines = seen["line_height"].as_f64().expect("a height in lines");
        assert!((lines - 1.0).abs() < 0.1, "{at}: {seen:#}");
        assert_boxes_unmoved(&seen["boxes"], &at);
    }
}

/// Focus on the "not sent" line and its open hint stay through refreshes that
/// change its count, add lines around it and take them away.
///
/// Mutation check: a random part in the id given to hintLabel -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_tiles_the_not_sent_hint_keeps_focus_across_refreshes() {
    let answers = [
        &["ok", "gate_blocked"][..],
        &["ok", "gate_blocked", "gate_blocked"],
        &[
            "upstream_error",
            "client_disconnect",
            "cancelled",
            "gate_blocked",
        ],
        &["ok", "gate_blocked", "gate_blocked", "gate_blocked"],
    ]
    .map(outcomes_series);

    let out = browser::run_scenario(&request_answers_scenario(
        "tiles-not-sent-focus",
        &json!(answers),
    ))
    .result;

    let rounds = out.as_array().expect("one observation per answer");
    let texts: Vec<&str> = rounds
        .iter()
        .map(|r| r["text"].as_str().expect("the line"))
        .collect();
    assert_eq!(
        texts,
        ["1 not sent", "2 not sent", "1 not sent", "3 not sent"]
    );
    for (i, round) in rounds.iter().enumerate() {
        let at = format!("answer {i}");
        let hint = &round["hint"];
        assert_eq!(hint["focused"], true, "{at}: {out:#}");
        assert_eq!(hint["shown"], true, "{at}: {out:#}");
        assert_eq!(hint["text"], NOT_SENT_MEANING, "{at}: {out:#}");
        assert_hint_beside(hint, &at);
    }
}

/// One request of a cache window: its fresh input, cache read and cache write
/// tokens, `None` where the provider reported no such count.
type CacheTurn = (i64, Option<i64>, Option<i64>);

/// The bucketed answer the Now tiles read, over a ledger holding one request
/// an hour, oldest first, each reporting what its `CacheTurn` says.
fn cache_series(turns: &[CacheTurn]) -> Value {
    use crate::handlers::status::panel_fixtures::{FIXTURE_NOW_MS, fixture_config};
    use crate::handlers::status::query::fixture::{Seed, query_answer, seed_ledger};
    let dir = tempfile::tempdir().expect("a temp dir");
    let db_path = dir.path().join("usage.db");
    let ids: Vec<String> = (0..turns.len()).map(|i| format!("turn-{i}")).collect();
    let seeds: Vec<Seed<'_>> = ids
        .iter()
        .zip((1_i64..=6).rev())
        .map(|(id, hours_ago)| {
            (
                id.as_str(),
                hours_ago,
                "fast",
                Some("sonnet"),
                Some("anthropic"),
                None,
                "ok",
                None,
            )
        })
        .collect();
    assert_eq!(seeds.len(), turns.len(), "at most six turns");
    seed_ledger(&db_path, &seeds, FIXTURE_NOW_MS);
    {
        let db = routectl_usage::open(&db_path).expect("open the fixture ledger");
        for (id, (input, read, written)) in ids.iter().zip(turns) {
            db.conn()
                .execute(
                    "UPDATE requests SET input_tokens = ?2, cache_read = ?3, \
                     cache_write_tokens = ?4, cache_write_lifetimes = NULL \
                     WHERE request_id = ?1",
                    rusqlite::params![id, input, read, written],
                )
                .expect("set a turn's counts");
        }
    }
    let body = json!({"window": "today", "group_by": "provider", "bucket": "hour"});
    let panel = query_answer(
        &db_path,
        fixture_config(),
        body.to_string().as_bytes(),
        FIXTURE_NOW_MS,
    )
    .expect("the route takes the body");
    assert!(panel.unavailable.is_none(), "the fixture read succeeds");
    serde_json::to_value(panel).expect("the query panel serializes")
}

/// Both cache tiles as drawn for each window of `windows`, in order.
fn cache_tiles(windows: &[&[CacheTurn]]) -> Vec<Value> {
    let answers: Vec<Value> = windows.iter().map(|w| cache_series(w)).collect();
    let set = format!("window.routectlCacheAnswers = {};", json!(answers));
    let snippets: &'static [&'static str] =
        Box::leak(vec![&*Box::leak(set.into_boxed_str()), TILES_DRIVER].into_boxed_slice());
    let out = browser::run_scenario(&browser::Scenario {
        name: "tiles-cache-reads",
        hash: "now",
        snippets,
        budget_ms: TILES_BUDGET_MS,
    })
    .result;
    let seen = out.as_array().expect("one observation per window").clone();
    assert_eq!(seen.len(), windows.len(), "{out:#}");
    seen
}

/// One window and what the two cache tiles say of it.
struct CacheWindow {
    name: &'static str,
    turns: [CacheTurn; 2],
    read: &'static str,
    read_lines: usize,
    traffic_note: &'static str,
    hit: &'static str,
    hit_note: &'static str,
}

const CACHE_WINDOWS: [CacheWindow; 6] = [
    CacheWindow {
        name: "written, no read reported",
        turns: [(1_200, None, Some(120)), (1_200, None, Some(120))],
        read: "-",
        read_lines: 0,
        traffic_note: "no cache read reported",
        hit: "-",
        hit_note: "no cache read reported",
    },
    CacheWindow {
        name: "nothing reported",
        turns: [(1_200, None, None), (1_200, None, None)],
        read: "-",
        read_lines: 0,
        traffic_note: "no cache read reported",
        hit: "-",
        hit_note: "no cache read reported",
    },
    CacheWindow {
        name: "written, zero read reported",
        turns: [(1_200, Some(0), Some(120)), (1_200, Some(0), Some(120))],
        read: "0",
        read_lines: 1,
        traffic_note: "0.0x read amplification",
        hit: "0%",
        hit_note: "no cache hits yet",
    },
    CacheWindow {
        name: "zeros over no prompt tokens",
        turns: [(0, Some(0), Some(0)), (0, Some(0), Some(0))],
        read: "0",
        read_lines: 1,
        traffic_note: "nothing written to cache yet",
        hit: "-",
        hit_note: "",
    },
    CacheWindow {
        name: "written and read",
        turns: [(400, Some(400), Some(200)), (400, Some(400), Some(200))],
        read: "800",
        read_lines: 1,
        traffic_note: "2.0x read amplification",
        hit: "40%",
        hit_note: "",
    },
    CacheWindow {
        name: "read, no write reported",
        turns: [(600, Some(400), None), (600, Some(400), None)],
        read: "800",
        read_lines: 1,
        traffic_note: "no cache write reported",
        hit: "40%",
        hit_note: "",
    },
];

/// A window whose provider reported no cache read has no read figure: a faint
/// `-`, no read line, and a note saying so under both cache tiles, whatever
/// was written. A reported zero is a measurement: it draws `0` and a line, and
/// only then does Cache hit say "no cache hits yet".
///
/// Mutation checks: cacheTrafficTile reading `t.cache_read_billed` -> red (the
/// first window reads "0"); its sparkline reading `m.cache_read_billed` -> red
/// (a read line in the first window); cacheHitNote saying "no cache hits yet"
/// for a null share -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_tiles_an_unreported_cache_read_is_no_value_and_a_zero_is_zero() {
    let turns: Vec<&[CacheTurn]> = CACHE_WINDOWS.iter().map(|w| &w.turns[..]).collect();

    let seen = cache_tiles(&turns);

    for (window, tiles) in CACHE_WINDOWS.iter().zip(&seen) {
        let name = window.name;
        assert_eq!(tiles["read"]["text"], window.read, "{name}: {tiles:#}");
        assert_eq!(
            tiles["read"]["faint"],
            matches!(window.read, "-" | "0"),
            "{name}: {tiles:#}"
        );
        assert_eq!(
            runs(&tiles["traffic_spark"], "a").len(),
            window.read_lines,
            "{name}: {tiles:#}"
        );
        assert_eq!(
            tiles["traffic_note"], window.traffic_note,
            "{name}: {tiles:#}"
        );
        assert_eq!(tiles["hit"]["text"], window.hit, "{name}: {tiles:#}");
        assert_eq!(tiles["hit_note"], window.hit_note, "{name}: {tiles:#}");
    }
    let written = &seen[0];
    assert_eq!(written["write"]["text"], "240", "{written:#}");
    assert_eq!(
        runs(&written["traffic_spark"], "b").len(),
        1,
        "positive control: the write line is drawn: {written:#}"
    );
}

/// In a window where some hours reported a cache read and some did not, the
/// read line breaks over the hours that did not and touches the baseline at
/// the one that reported zero, beside a write line that stays whole. The hit
/// line breaks at the same hours.
///
/// Mutation check: the sparkline reading `m.cache_read_billed` -> red (one
/// unbroken line).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_tiles_unreported_cache_read_hours_break_the_read_line() {
    let turns: [CacheTurn; 6] = [
        (100, Some(800), Some(120)),
        (100, Some(600), Some(120)),
        (100, None, Some(120)),
        (100, None, Some(120)),
        (100, Some(0), Some(120)),
        (100, Some(900), Some(120)),
    ];

    let seen = &cache_tiles(&[&turns])[0];

    let write = runs(&seen["traffic_spark"], "b");
    assert_eq!(write.len(), 1, "{seen:#}");
    let hours = xs(&write[0]);
    assert_eq!(
        hours.len(),
        turns.len(),
        "one write point an hour: {seen:#}"
    );
    for (tile, spark) in [
        ("traffic", &seen["traffic_spark"]),
        ("hit", &seen["hit_spark"]),
    ] {
        let read = runs(spark, "a");
        assert_eq!(read.len(), 2, "{tile}: {seen:#}");
        assert_eq!(xs(&read[0]), hours[..2], "{tile}: {seen:#}");
        assert_eq!(xs(&read[1]), hours[4..], "{tile}: {seen:#}");
        assert_eq!(read[1][0].1, SPARK_BASELINE_Y, "{tile}: {seen:#}");
    }
}

/// A trend line that is zero in every bucket runs along the baseline with
/// no fill; one at the same value above zero keeps its place at mid-height,
/// filled, and one with zeros among its values is filled as before.
///
/// Mutation checks: draw `H / 2` for an all-zero line in sparkSvg -> red;
/// pass `s.fill` alone to drawSegments -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_tiles_an_all_zero_line_runs_on_the_baseline_unfilled() {
    let rounds = run("tiles-flat-lines");
    let heights = |round: usize| {
        let line = runs(&rounds[round], "a");
        assert_eq!(line.len(), 1, "{rounds:#?}");
        line[0].iter().map(|p| p.1).collect::<Vec<f64>>()
    };

    assert_eq!(heights(0), [SPARK_BASELINE_Y; 6], "{rounds:#?}");
    assert_eq!(rounds[0]["polygons"], 0, "{rounds:#?}");
    assert_eq!(heights(1), [12.0; 6], "{rounds:#?}");
    assert_eq!(rounds[1]["polygons"], 1, "{rounds:#?}");
    assert_eq!(heights(2)[1], SPARK_BASELINE_Y, "{rounds:#?}");
    assert_eq!(rounds[2]["polygons"], 1, "{rounds:#?}");
}
