// Models that could not load, drawn on Now and Doctor in a real headless
// Chrome from the list the daemon's own builder makes: each item's words, fix
// and link, the verdict with its color, and the fit of long names and a
// four-model item at the narrow floor and with the text doubled. `include!`d
// into a child module of `page::tests` beside `browser`; the scenarios live
// in page_browser_model_load_driver.js.

use serde_json::{Value, json};

use super::browser_layout::{DEFAULT_TEXT, FLOOR, Setup, TEXT_200};
use crate::commands::doctor::SeatFix;
use crate::commands::doctor::attention::{AttentionInputs, LoadFailureSnapshot, build};
use crate::handlers::status::panel_fixtures::FIXTURE_NOW_MS;
use routectl_router::{LoadFailureCause, ModelLoadFailure};

const MODEL_LOAD_DRIVER: &str = include_str!("page_browser_model_load_driver.js");

const MODEL_LOAD_BUDGET_MS: u64 = 40_000;

const LONG_NAME_LEN: usize = 60;

/// A model name of [`LONG_NAME_LEN`] characters with nowhere to break.
fn long_name(n: usize) -> String {
    format!("{}{n}", "m".repeat(LONG_NAME_LEN - 1))
}

fn failure(model: String, entry: &str, cause: LoadFailureCause) -> LoadFailureSnapshot {
    LoadFailureSnapshot {
        failure: ModelLoadFailure {
            model,
            provider_entry: entry.to_string(),
            cause,
        },
        account: None,
        entry_fix: SeatFix::Credential {
            entry: entry.to_string(),
            scheme: None,
        },
    }
}

/// The attention data for four long-named models on one login that is not
/// stored, and one long-named model whose variable is not set.
fn served_list() -> Value {
    let mut load_failures: Vec<LoadFailureSnapshot> = (1..=4)
        .map(|n| {
            let cause = LoadFailureCause::LoginNotStored {
                provider: "codex".to_string(),
                label: Some("work".to_string()),
            };
            failure(long_name(n), "codex-one", cause)
        })
        .collect();
    load_failures.push(failure(
        long_name(5),
        "relay",
        LoadFailureCause::EnvNotSet {
            name: Some("RELAY_KEY".to_string()),
        },
    ));
    let list = build(&AttentionInputs {
        now_ms: FIXTURE_NOW_MS,
        load_failures,
        ..AttentionInputs::default()
    });
    let mut data = serde_json::to_value(list).expect("the list serializes");
    data["coverage"] = json!({ "doctor": "current" });
    data
}

fn run(setup: &Setup, name: &'static str, hash: &'static str, served: &Value) -> Value {
    let set: &'static str =
        Box::leak(format!("window.routectlModelLoad = {served};").into_boxed_str());
    let scenario = browser::Scenario {
        name,
        hash,
        snippets: Box::leak(vec![set, MODEL_LOAD_DRIVER].into_boxed_slice()),
        budget_ms: MODEL_LOAD_BUDGET_MS,
    };
    let window = format!("--window-size={},900", setup.width);
    let preferences = json!({ "webkit": { "webprefs": { "default_font_size": setup.font_px } } });
    browser::run_scenario_in_profile(&scenario, &[&window], &preferences).result
}

/// Both views draw every item as the daemon worded it, with its fix, a link
/// to Accounts and an amber verdict, and nothing is cut off or pushed out of
/// its box at any supported size.
///
/// Mutation checks: drop `overflow-wrap` from `.attn-cause` -> red (the long
/// names run out of the row); drop it from `.verdict-text` -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_that_did_not_load_read_in_full_on_now_and_doctor() {
    let served = served_list();
    let items = served["items"].as_array().expect("served items");
    assert_eq!(items.len(), 2, "premise: {served:#}");
    assert_eq!(items[1]["subject"], long_name(5), "premise: {served:#}");
    for setup in [&FLOOR, &DEFAULT_TEXT, &TEXT_200] {
        for view in ["now", "doctor"] {
            let at = format!("{view} at {}", setup.name);

            let out = run(setup, "model-load-items", view, &served);

            assert_eq!(out["view"], view, "{at}");
            assert_eq!(out["inner_width"], setup.width, "{at}");
            assert_eq!(
                out["root_font_px"].as_f64(),
                Some(f64::from(setup.font_px)),
                "{at}"
            );
            assert_eq!(out["page_scrolls_sideways"], false, "{at}: {out:#}");
            assert_eq!(out["badge"], "2", "{at}: {out:#}");
            let drawn = out["items"].as_array().expect("drawn items");
            assert_eq!(drawn.len(), items.len(), "{at}: {out:#}");
            for (item, row) in items.iter().zip(drawn) {
                for field in ["subject", "cause", "fix", "remediation"] {
                    assert_eq!(row[field], item[field], "{at}, {field}: {row:#}");
                }
                assert_eq!(row["href"], "#accounts", "{at}: {row:#}");
                assert_eq!(row["link_text"], "See Accounts", "{at}: {row:#}");
                assert_eq!(row["spills"], false, "{at}: {row:#}");
            }
            let verdict = &out["verdict"];
            assert_eq!(verdict["word"], "Degraded", "{at}: {out:#}");
            assert_eq!(verdict["word_color"], out["warn"], "{at}: {out:#}");
            assert_eq!(verdict["is_warn"], true, "{at}: {out:#}");
            assert_eq!(verdict["text"], served["verdict"]["text"], "{at}");
            assert_eq!(verdict["href"], "#accounts", "{at}: {out:#}");
            assert_eq!(verdict["spills"], false, "{at}: {out:#}");
        }
    }
}

#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_a_model_that_did_not_load_links_to_accounts() {
    let served = served_list();

    let out = run(&DEFAULT_TEXT, "model-load-link", "now", &served);

    assert_eq!(out["hash"], "#accounts", "{out:#}");
}
