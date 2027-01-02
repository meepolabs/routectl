// A request limit that keeps holding requests back, on Now, Doctor and
// Traffic in a real headless Chrome: the item and the top line the daemon's
// own builder makes, their fit for a long model name, and the way from Now to
// the requests not sent. `include!`d into a child module of `page::tests`
// beside `browser_model_load`, whose driver serves the attention list.

use serde_json::{Value, json};

use super::browser_layout::{DEFAULT_TEXT, FLOOR, TEXT_200};
use super::browser_model_load::{MODEL_LOAD_BUDGET_MS, MODEL_LOAD_DRIVER, long_name, run, served};
use crate::commands::doctor::attention::AttentionInputs;
use crate::handlers::status::panel_fixtures::{FIXTURE_NOW_MS, fixture_config};
use routectl_router::{RequestLimitPlace, RequestLimitStatus};

const REQUEST_LIMIT_DRIVER: &str = include_str!("page_browser_request_limit_driver.js");

const HELD: usize = 3;

/// The attention data while `model`'s limit of zero holds its requests back.
fn limited_list(model: &str) -> Value {
    let held = u32::try_from(HELD).expect("a count");
    served(&AttentionInputs {
        now_ms: FIXTURE_NOW_MS,
        request_limits: vec![RequestLimitStatus {
            model: model.to_string(),
            place: RequestLimitPlace::ProviderEntry(long_name(2)),
            held,
            let_through: 0,
            minutes_held: held,
        }],
        ..AttentionInputs::default()
    })
}

/// The answers to the usage reads over a ledger with [`HELD`] requests of
/// `model` that were not sent.
fn usage(model: &str) -> Value {
    let ids: Vec<String> = (0..HELD).map(|n| format!("held-{n}")).collect();
    let seeds: Vec<crate::handlers::status::query::fixture::Seed<'_>> = ids
        .iter()
        .map(|id| {
            let served = (Some(model), Some("anthropic"));
            (
                id.as_str(),
                1,
                model,
                served.0,
                served.1,
                None,
                "gate_blocked",
                None,
            )
        })
        .collect();
    let answer =
        |body: Value| super::browser_traffic::served_answer(fixture_config(), &seeds, &body);
    json!({
        "series": answer(json!({"window": "today", "group_by": "provider", "bucket": "hour"})),
        "model": answer(json!({"window": "today", "group_by": "model"})),
    })
}

/// While requests are held back, Now does not read as healthy beside the
/// "not sent" count, and the item's link leads to that count by model, on the
/// range the page opens with.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_a_limit_that_holds_requests_back_leads_from_now_to_the_count_on_traffic() {
    let model = long_name(1);
    let set = format!(
        "window.routectlModelLoad = {};\nwindow.routectlRequestLimitUsage = {};",
        limited_list(&model),
        usage(&model)
    );
    let snippets = vec![
        &*Box::leak(set.into_boxed_str()),
        MODEL_LOAD_DRIVER,
        REQUEST_LIMIT_DRIVER,
    ];

    let out = browser::run_scenario(&browser::Scenario {
        name: "request-limit-to-traffic",
        hash: "now",
        snippets: Box::leak(snippets.into_boxed_slice()),
        budget_ms: MODEL_LOAD_BUDGET_MS,
    })
    .result;

    assert_eq!(out["now_not_sent"], "3 not sent", "premise: {out:#}");
    assert_eq!(
        out["verdict"],
        format!("{model}: Request limit reached, more requests held back than let through"),
        "{out:#}"
    );
    assert_eq!(out["verdict_href"], "#traffic", "{out:#}");
    assert_eq!(out["item_link"], "See Traffic", "{out:#}");
    assert_eq!(out["hash"], "#traffic", "{out:#}");
    assert_eq!(
        out["traffic"],
        json!([{ "label": model, "not_sent": "3 not sent" }]),
        "{out:#}"
    );
}

/// Both views draw the item as the daemon worded it, with its fix and link,
/// and a long model or provider entry name is cut off nowhere, at any
/// supported size.
///
/// Mutation check: drop `overflow-wrap` from `.attn-remediation-text` -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_a_limit_that_holds_requests_back_reads_in_full_on_now_and_doctor() {
    let model = long_name(1);
    let list = limited_list(&model);
    let item = &list["items"][0];
    for setup in [&FLOOR, &DEFAULT_TEXT, &TEXT_200] {
        for view in ["now", "doctor"] {
            let at = format!("{view} at {}", setup.name);

            let out = run(setup, "model-load-items", view, &list);

            assert_eq!(out["view"], view, "{at}");
            assert_eq!(out["inner_width"], setup.width, "{at}");
            assert_eq!(out["page_scrolls_sideways"], false, "{at}: {out:#}");
            assert_eq!(out["badge"], "1", "{at}: {out:#}");
            let drawn = out["items"].as_array().expect("drawn items");
            assert_eq!(drawn.len(), 1, "{at}: {out:#}");
            let row = &drawn[0];
            assert_eq!(row["subject"], model, "{at}: {row:#}");
            for field in ["cause", "fix", "remediation"] {
                assert_eq!(row[field], item[field], "{at}, {field}: {row:#}");
            }
            assert_eq!(row["href"], "#traffic", "{at}: {row:#}");
            assert_eq!(row["spills"], false, "{at}: {row:#}");
            let verdict = &out["verdict"];
            assert_eq!(verdict["word"], "Degraded", "{at}: {out:#}");
            assert_eq!(verdict["text"], list["verdict"]["text"], "{at}");
            assert_eq!(verdict["href"], "#traffic", "{at}: {out:#}");
            assert_eq!(verdict["spills"], false, "{at}: {out:#}");
            assert_eq!(verdict["fit"]["inside"], true, "{at}: {out:#}");
            assert_eq!(verdict["fit"]["end_shows"], true, "{at}: {out:#}");
            assert_eq!(verdict["fit"]["overlaps"], false, "{at}: {out:#}");
        }
    }
}
