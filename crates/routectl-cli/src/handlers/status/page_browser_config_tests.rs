// The Config view's Models card in a real headless Chrome: one note above
// the table names the price table in use, its date as the payload carries
// it, the command that replaces it and the key that overrides one model,
// both as copyable code; a price row names its source only where it is not
// that table. `include!`d into a child module of `page::tests` beside
// `browser`; the scenario lives in page_browser_config_driver.js.

use serde_json::Value;

const CONFIG_DRIVER: &str = include_str!("page_browser_config_driver.js");

const CONFIG_BUDGET_MS: u64 = 30_000;

/// A table date no fixture or release carries, so a date written into the
/// page cannot match it.
const PLANTED_DATE: &str = "2026-08-14";

/// A second planted date for the table that is not in use.
const OTHER_DATE: &str = "2026-07-03";

fn price_note(mode: &str) -> Value {
    let set = format!(
        "window.routectlConfigPrices = {{ mode: '{mode}', date: '{PLANTED_DATE}', \
         otherDate: '{OTHER_DATE}' }};"
    );
    let snippets: &'static [&'static str] =
        Box::leak(vec![&*Box::leak(set.into_boxed_str()), CONFIG_DRIVER].into_boxed_slice());
    browser::run_scenario(&browser::Scenario {
        name: "config-price-note",
        hash: "config",
        snippets,
        budget_ms: CONFIG_BUDGET_MS,
    })
    .result
}

fn note(report: &Value) -> &str {
    report["note"].as_str().expect("the note text")
}

/// Every price pair drawn, as (model, label, value).
fn price_values(report: &Value) -> Vec<(String, String, String)> {
    let models = report["models"].as_array().expect("model rows");
    models
        .iter()
        .flat_map(|m| {
            let model = m["model"].as_str().expect("a model name").to_owned();
            m["pairs"]
                .as_array()
                .expect("price pairs")
                .iter()
                .map(move |p| {
                    (
                        model.clone(),
                        p["label"].as_str().expect("a label").to_owned(),
                        p["value"].as_str().expect("a value").to_owned(),
                    )
                })
        })
        .collect()
}

fn value_of(report: &Value, model: &str, label_start: &str) -> String {
    price_values(report)
        .into_iter()
        .find(|(m, l, _)| m == model && l.starts_with(label_start))
        .map_or_else(
            || panic!("{model} {label_start}: {report:#}"),
            |(_, _, v)| v,
        )
}

/// The served fixture's refreshed table date, read from the panel the page
/// is given.
fn served_refreshed_date() -> String {
    let agg = crate::handlers::status::panel_fixtures::aggregate_json();
    agg["panels"]["config"]["data"]["models"]
        .as_array()
        .expect("models")
        .iter()
        .flat_map(|m| m["prices"].as_array().expect("prices").iter())
        .find(|p| p["source"] == "refreshed")
        .and_then(|p| p["table_date"].as_str())
        .expect("the fixture prices a field from its refreshed table")
        .to_owned()
}

/// With every table-priced field from the shipped table, the note names that
/// table and the payload's date, and no price row repeats the date or the
/// table; the fields the table does not supply keep their marks: the model's
/// own price `(config override)`, the 1h write `(derived)`, an unpriced
/// field `unknown`. No row of the table's detail reads the wire token
/// `model-config`: the context window the model's block sets reads
/// `(config override)` too.
///
/// Mutation checks: return the payload's date as a literal in
/// `priceTableNote` -> red (the planted date); drop the
/// `p.source === table.source` early return in `pricePair` -> red (rows
/// repeat the date); return `String(source)` from `sourceWords` -> red
/// (`(model-config)`).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_config_price_note_names_the_shipped_table_once() {
    let report = price_note("shipped");

    let text = note(&report);
    assert!(text.contains("shipped"), "{text}");
    assert!(text.contains(PLANTED_DATE), "{text}");
    let repeats: Vec<_> = price_values(&report)
        .into_iter()
        .filter(|(_, _, v)| v.contains(PLANTED_DATE) || v.contains("shipped"))
        .collect();
    assert_eq!(repeats, [], "rows repeating the table in use");
    assert_eq!(
        value_of(&report, "sonnet", "Input"),
        "3",
        "a table-priced field reads its figure alone"
    );
    assert_eq!(
        value_of(&report, "sonnet", "Output"),
        "15 (config override)"
    );
    assert_eq!(value_of(&report, "sonnet", "Cache write 1h"), "6 (derived)");
    assert_eq!(value_of(&report, "sonnet", "Cache read"), "unknown");
    assert_eq!(
        value_of(&report, "glm", "Cache write 30m"),
        "1.5 (config override)"
    );
    let window = report["windows"]
        .as_array()
        .expect("context windows")
        .iter()
        .find(|w| w["model"] == "sonnet")
        .unwrap_or_else(|| panic!("sonnet's window: {report:#}"));
    assert_eq!(window["value"], "200K (config override)", "{report:#}");
    assert_eq!(
        report["detail_text"]
            .as_str()
            .expect("the detail text")
            .matches("model-config")
            .count(),
        0,
        "{report:#}"
    );
}

/// The note names the command, models.dev and the per-model override key,
/// the two as the page's copyable command chips, on at most two lines above
/// the table, and reads the served refreshed table's date.
///
/// Mutation check: build the command with `document.createTextNode` instead
/// of `copyableCode` -> red (two chips expected).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_config_price_note_names_the_command_and_override_as_code() {
    let report = price_note("served");
    let served_date = served_refreshed_date();

    let text = note(&report);
    assert!(
        text.contains("refreshed") && text.contains(&served_date),
        "{text}"
    );
    assert!(text.contains("models.dev"), "{text}");
    let codes = report["codes"].as_array().expect("code chips");
    let chips: Vec<&str> = codes.iter().filter_map(|c| c["text"].as_str()).collect();
    assert_eq!(chips, ["routectl prices refresh", "[models.X.pricing]"]);
    for code in codes {
        assert_eq!(code["cls"], "docfix-code", "{code:#}");
        assert_eq!(code["copy"], true, "{code:#}");
        assert_eq!(code["tab_index"], 0, "{code:#}");
    }
    assert_eq!(report["note_before_table"], true, "{report:#}");
    assert!(
        report["note_lines"]
            .as_u64()
            .is_some_and(|n| (1..=2).contains(&n)),
        "{report:#}"
    );
    let dated: Vec<_> = price_values(&report)
        .into_iter()
        .filter(|(_, _, v)| v.contains(&served_date))
        .collect();
    assert_eq!(dated, [], "rows repeating the refreshed date");
}

/// Prices from both tables: the note names the table most prices come from,
/// and a price from the other table names that table and its date on its
/// row.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_config_price_from_the_other_table_names_it_on_its_row() {
    let report = price_note("mixed");

    assert!(note(&report).contains("refreshed"), "{report:#}");
    let marked: Vec<_> = price_values(&report)
        .into_iter()
        .filter(|(_, _, v)| v.ends_with(&format!("(shipped {OTHER_DATE})")))
        .collect();
    assert_eq!(marked.len(), 1, "{marked:?}");
}

/// No field from any table: the note says so, still names the command and
/// the override, and claims no date.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_config_price_note_with_no_table_claims_no_date() {
    let report = price_note("none");

    let text = note(&report);
    assert!(
        text.starts_with("No model here is priced from a price table."),
        "{text}"
    );
    assert!(
        text.contains("routectl prices refresh") && text.contains("[models.X.pricing]"),
        "{text}"
    );
    assert!(!text.contains("dated"), "{text}");
    assert_eq!(value_of(&report, "glm", "Input"), "unknown");
}
