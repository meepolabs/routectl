// Models that could not load, drawn on Now and Doctor in a real headless
// Chrome from the list the daemon's own builder makes: each item's words, fix
// and link, the verdict with its color, and the fit of long names, a
// four-model item and the longest top line at the narrow floor and with the
// text doubled. `include!`d
// into a child module of `page::tests` beside `browser`; the scenarios live
// in page_browser_model_load_driver.js.

use serde_json::{Value, json};

use super::browser_layout::{DEFAULT_TEXT, FLOOR, Setup, TEXT_200};
use crate::commands::doctor::SeatFix;
use crate::commands::doctor::attention::{
    AccountSnapshot, AttentionInputs, CredentialState, LoadFailureSnapshot, RouteSnapshot, build,
};
use crate::handlers::status::panel_fixtures::FIXTURE_NOW_MS;
use routectl_router::{Billing, Finding, LoadFailureCause, ModelLoadFailure, Status};

pub(super) const MODEL_LOAD_DRIVER: &str = include_str!("page_browser_model_load_driver.js");

pub(super) const MODEL_LOAD_BUDGET_MS: u64 = 40_000;

const LONG_NAME_LEN: usize = 60;

/// The accounts the two items of [`served_list`] are about.
const ACCOUNTS: [&str; 2] = ["codex#work", "#relay"];

/// A model name of [`LONG_NAME_LEN`] characters with nowhere to break.
pub(super) fn long_name(n: usize) -> String {
    format!("{}{n}", "m".repeat(LONG_NAME_LEN - 1))
}

fn failure(
    model: String,
    entry: &str,
    account: &str,
    cause: LoadFailureCause,
) -> LoadFailureSnapshot {
    LoadFailureSnapshot {
        failure: ModelLoadFailure {
            model,
            provider_entry: entry.to_string(),
            cause,
        },
        account: Some(account.to_string()),
        entry_fix: SeatFix::Credential {
            entry: entry.to_string(),
            scheme: None,
        },
        unreadable_file: None,
    }
}

fn configured(account: &str) -> AccountSnapshot {
    AccountSnapshot {
        account: account.to_string(),
        display: account.to_string(),
        credential: CredentialState::Usable,
        fix: None,
        remediation: None,
        refresh_failure: None,
        poll_failure: None,
        windows: Vec::new(),
        billing: Billing::Unknown,
        billing_fresh: false,
    }
}

fn loaded_route(account: &str) -> RouteSnapshot {
    RouteSnapshot {
        state_key: format!("loaded on {account}"),
        provider_entry: "loaded".to_string(),
        account: Some(account.to_string()),
        last_outcome: None,
        circuit_open: false,
        retrying: false,
        open_since_ms: None,
    }
}

/// The attention data for four long-named models on one login that is not
/// stored, and one long-named model whose variable is not set, while another
/// model on each account in `loaded` did load.
fn served_list(loaded: &[&str]) -> Value {
    let mut load_failures: Vec<LoadFailureSnapshot> = (1..=4)
        .map(|n| {
            let cause = LoadFailureCause::LoginNotStored {
                provider: "codex".to_string(),
                label: Some("work".to_string()),
            };
            failure(long_name(n), "codex-one", ACCOUNTS[0], cause)
        })
        .collect();
    load_failures.push(failure(
        long_name(5),
        "relay",
        ACCOUNTS[1],
        LoadFailureCause::EnvNotSet {
            name: Some("RELAY_KEY".to_string()),
        },
    ));
    served(&AttentionInputs {
        now_ms: FIXTURE_NOW_MS,
        load_failures,
        accounts: ACCOUNTS.map(configured).to_vec(),
        routes: loaded.iter().copied().map(loaded_route).collect(),
        ..AttentionInputs::default()
    })
}

/// The attention data whose top line is the longest: several models on a
/// long-named entry with the longest fixed reason, beside another item and a
/// doctor failure.
fn served_longest_line() -> Value {
    let unreadable = |n: usize, entry: &str, account: &str| {
        failure(
            long_name(n),
            entry,
            account,
            LoadFailureCause::LoginsUnreadable,
        )
    };
    let entry = format!("a-{}", "p".repeat(LONG_NAME_LEN - 2));
    let mut load_failures: Vec<LoadFailureSnapshot> = (1..=4)
        .map(|n| unreadable(n, &entry, ACCOUNTS[0]))
        .collect();
    load_failures.push(unreadable(5, "relay", ACCOUNTS[1]));
    served(&AttentionInputs {
        now_ms: FIXTURE_NOW_MS,
        load_failures,
        accounts: ACCOUNTS.map(configured).to_vec(),
        doctor_findings: vec![Finding {
            section: "auth",
            name: "oauth credentials".to_string(),
            status: Status::Fail,
            detail: "credential store could not be opened".to_string(),
            remediation: None,
        }],
        ..AttentionInputs::default()
    })
}

pub(super) fn served(inputs: &AttentionInputs) -> Value {
    let list = build(inputs);
    let mut data = serde_json::to_value(list).expect("the list serializes");
    data["coverage"] = json!({ "doctor": "current" });
    data
}

pub(super) fn run(setup: &Setup, name: &'static str, hash: &'static str, served: &Value) -> Value {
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
    let served = served_list(&[]);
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

/// The longest top line wraps in the strip at the narrow floor and is readable
/// to its last character, clear of its link and the tabs.
///
/// Mutation check: `white-space: nowrap` on `.verdict-text` -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_the_longest_top_line_wraps_and_reads_to_its_end() {
    let served = served_longest_line();
    let text = served["verdict"]["text"].as_str().expect("the top line");
    assert!(
        text.ends_with(
            ": 4 models failed to load (the file with the stored logins could not be read), \
             and 1 more; 1 other item needs attention"
        ),
        "premise: {text}"
    );
    for view in ["now", "doctor"] {
        let out = run(&FLOOR, "model-load-items", view, &served);

        assert_eq!(out["view"], view, "{out:#}");
        assert_eq!(out["inner_width"], FLOOR.width, "{view}");
        assert_eq!(out["page_scrolls_sideways"], false, "{view}: {out:#}");
        let verdict = &out["verdict"];
        assert_eq!(verdict["text"], text, "{view}");
        assert_eq!(verdict["spills"], false, "{view}: {verdict:#}");
        let fit = &verdict["fit"];
        assert!(fit["lines"].as_u64() > Some(1), "{view}: {fit:#}");
        assert_eq!(fit["inside"], true, "{view}: {fit:#}");
        assert_eq!(fit["end_shows"], true, "{view}: {fit:#}");
        assert_eq!(fit["others"], 2, "{view}: the tabs and the link: {fit:#}");
        assert_eq!(fit["overlaps"], false, "{view}: {fit:#}");
    }
}

#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_a_model_that_did_not_load_links_to_accounts() {
    let served = served_list(&[]);

    let out = run(&DEFAULT_TEXT, "model-load-link", "now", &served);

    assert_eq!(out["hash"], "#accounts", "{out:#}");
}

/// While another model on each account loaded, Accounts shows neither as
/// failed to load, so no item and no top line on Now or Doctor links there.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_a_model_on_a_login_that_serves_another_has_no_link() {
    let served = served_list(&ACCOUNTS);
    let items = served["items"].as_array().expect("served items");
    for view in ["now", "doctor"] {
        let out = run(&DEFAULT_TEXT, "model-load-items", view, &served);

        assert_eq!(out["view"], view, "{out:#}");
        let drawn = out["items"].as_array().expect("drawn items");
        assert_eq!(drawn.len(), items.len(), "{view}: {out:#}");
        for (item, row) in items.iter().zip(drawn) {
            assert_eq!(row["cause"], item["cause"], "{view}: {row:#}");
            assert_eq!(row["href"], Value::Null, "{view}: {row:#}");
        }
        assert_eq!(out["verdict"]["text"], served["verdict"]["text"], "{view}");
        assert_eq!(out["verdict"]["href"], Value::Null, "{view}: {out:#}");
    }
}
