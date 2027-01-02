// The Models view in a real headless Chrome: one list item per upstream
// model beside one pane with the picked model's lanes, worst state first,
// with one cause line over the models one attention item names, models no
// request reached in seven days in a muted section at the end (none before
// that read answers, and kept when a refresh of it fails), the picked pane
// kept across refreshes and a lane changing state, the keyboard, the pick's
// announcement, fade and stacked layout, raw state with the attention list
// down, transit wording, and a nickname link that lands on Traffic scoped
// to it. `include!`d into a child module of `page::tests` beside
// `browser`; the scenarios live in page_browser_models_driver.js.

use serde_json::{Value, json};

use crate::handlers::status::panel_fixtures::FIXTURE_NOW_MS;
use crate::handlers::status::ui_case_fixtures::{CaseSource, SPACED_LABEL, UiCase};

use super::browser_layout::{DEFAULT_TEXT, FLOOR, LAYOUT_SLACK_PX, Setup, TEXT_200};

const MODELS_DRIVER: &str = include_str!("page_browser_models_driver.js");

const MODELS_BUDGET_MS: u64 = 40_000;

/// Serve the driver's FLEET in place of the populated lanes.
const FLEET: &str = "window.routectlModels = { fleet: true };";

/// The FLEET's distinct upstreams.
const FLEET_MODELS: usize = 8;

/// The passthrough hop's three models, each one lane on the hop entry.
const HOP_MODELS: [&str; 3] = ["claude-codex-sol", "claude-codex-terra", "claude-opus-5-5"];

/// A wide window: the list and the pane side by side.
const WIDE: &str = "--window-size=1440,900";

/// Forces the reduced-motion preference.
const REDUCED_MOTION: &str = "--force-prefers-reduced-motion";

fn populated(name: &'static str, snippets: &'static [&'static str]) -> Value {
    populated_with(name, snippets, &[WIDE])
}

fn populated_with(
    name: &'static str,
    snippets: &'static [&'static str],
    switches: &[&str],
) -> Value {
    browser::run_scenario_with(
        &browser::Scenario {
            name,
            hash: "models",
            snippets,
            budget_ms: MODELS_BUDGET_MS,
        },
        switches,
    )
    .result
}

fn hop_case(snippets: &'static [&'static str]) -> Value {
    hop_case_named("models-rows", snippets)
}

fn hop_case_named(name: &'static str, snippets: &'static [&'static str]) -> Value {
    case_named(UiCase::PassthroughHop, name, snippets)
}

fn case_named(case: UiCase, name: &'static str, snippets: &'static [&'static str]) -> Value {
    browser::run_case_scenario_with(
        &browser::Scenario {
            name,
            hash: "models",
            snippets,
            budget_ms: MODELS_BUDGET_MS,
        },
        browser::CaseServed {
            source: CaseSource::open(case, FIXTURE_NOW_MS, "127.0.0.1:8787"),
            now_ms: Some(FIXTURE_NOW_MS),
        },
        &[WIDE],
    )
    .result
}

fn drawn(result: &Value) -> &Vec<Value> {
    result["rows"].as_array().expect("rows drawn")
}

/// The page's `idKey` of `raw`.
fn id_key(raw: &str) -> String {
    raw.chars().fold(String::from("k"), |mut out, ch| {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
        } else {
            out.push_str(&format!("_{:x}_", u32::from(ch)));
        }
        out
    })
}

/// The page's id of the list item of model `upstream`.
fn model_id(upstream: &str) -> String {
    format!("models-lanes-item-{}", id_key(upstream))
}

/// The ids of the list's entries in order: cause lines and model items.
fn ids_in(result: &Value) -> Vec<&str> {
    drawn(result)
        .iter()
        .map(|r| r["id"].as_str().expect("an id"))
        .collect()
}

fn model_row<'a>(result: &'a Value, upstream: &str) -> &'a Value {
    let id = model_id(upstream);
    drawn(result)
        .iter()
        .find(|r| r["id"] == id.as_str())
        .unwrap_or_else(|| panic!("no `{upstream}` item: {result:#}"))
}

/// The pane of model `upstream` among those `models-fleet` read.
fn pane_of<'a>(result: &'a Value, upstream: &str) -> &'a Value {
    result["panes"]
        .as_array()
        .expect("panes read")
        .iter()
        .find(|p| p["upstream"] == upstream)
        .unwrap_or_else(|| panic!("no `{upstream}` pane: {result:#}"))
}

/// The model items in the list, both sections.
fn models_of(result: &Value) -> Vec<&Value> {
    drawn(result)
        .iter()
        .filter(|r| r["kind"] == "model")
        .collect()
}

fn strs(v: &Value) -> Vec<&str> {
    v.as_array()
        .unwrap_or_else(|| panic!("an array: {v:#}"))
        .iter()
        .map(|x| x.as_str().unwrap_or_else(|| panic!("a string: {x:#}")))
        .collect()
}

/// The active attention items `case` serves, by key: each item's subject.
fn case_subjects(case: UiCase) -> std::collections::BTreeMap<String, String> {
    let agg = CaseSource::open(case, FIXTURE_NOW_MS, "127.0.0.1:8787").aggregate(FIXTURE_NOW_MS);
    agg["panels"]["attention"]["data"]["items"]
        .as_array()
        .expect("items")
        .iter()
        .filter(|item| item["state"] != "recovered")
        .map(|item| {
            (
                item["key"].as_str().expect("a key").to_owned(),
                item["subject"].as_str().expect("a subject").to_owned(),
            )
        })
        .collect()
}

/// Every cause line over Models rows leads with its attention item's
/// subject, the field the Now card heads the same item with, ahead of the
/// lane count and the cause words: the passthrough entry over its broken
/// routes, the logged-out seat over its lane. With the attention list down
/// no item names a subject, and no line draws one.
///
/// Mutation checks: drop the subject span in modelsCauseLine -> red (no
/// subject); append it after the count -> red (the count leads).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_a_cause_line_leads_with_its_subject() {
    for case in [UiCase::PassthroughHop, UiCase::LoggedOut] {
        let subjects = case_subjects(case);
        let result = case_named(case, "models-rows", &[MODELS_DRIVER]);
        let causes: Vec<&Value> = drawn(&result)
            .iter()
            .filter(|r| r["kind"] == "cause")
            .collect();
        assert!(!causes.is_empty(), "{case:?}: a cause line: {result:#}");
        for cause in causes {
            let (key, subject) = subjects
                .iter()
                .find(|(key, _)| cause["id"] == format!("models-cause-{}", id_key(key)))
                .unwrap_or_else(|| panic!("{case:?}: no item for {cause:#}"));
            assert!(!subject.is_empty(), "{case:?} {key}");
            assert_eq!(cause["subject"], subject.as_str(), "{case:?}: {cause:#}");
            assert_eq!(
                cause["lead"], "models-cause-subject",
                "{case:?}: the subject leads: {cause:#}"
            );
        }
    }

    let down = hop_case(&[
        "window.routectlModels = { attentionDown: true };",
        MODELS_DRIVER,
    ]);
    for cause in drawn(&down).iter().filter(|r| r["kind"] == "cause") {
        assert_eq!(cause["subject"], Value::Null, "{cause:#}");
        assert_eq!(cause["lead"], "models-cause-count", "{cause:#}");
    }
}

fn hop_item_key() -> String {
    let agg = CaseSource::open(UiCase::PassthroughHop, FIXTURE_NOW_MS, "127.0.0.1:8787")
        .aggregate(FIXTURE_NOW_MS);
    agg["panels"]["attention"]["data"]["items"]
        .as_array()
        .expect("items")
        .iter()
        .find(|item| item["kind"] == "provider_failing")
        .and_then(|item| item["key"].as_str())
        .expect("the hop case lists one provider fold")
        .to_owned()
}

/// The passthrough hop: one cause line, carrying the attention item's own
/// words and the lane count, sits over the three hop models, which come
/// first by upstream. The busy entry and the two pool seats send one
/// upstream, so they are one model of three lanes; the busy lane carried a
/// request, so the seats nothing reached stay with it among the models in
/// use and nothing moves to the muted section.
///
/// Mutation checks: move a model when any lane would (`some` for `every` in
/// modelsGroupIsUnused) -> red (the sonnet model moves); give each lane
/// after a model's first its own group in modelsGroups -> red (the seat
/// lanes become models of their own and move).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_one_cause_line_over_the_hop_and_a_used_lane_keeps_its_model() {
    let key = hop_item_key();

    let result = hop_case(&[MODELS_DRIVER]);

    let causes: Vec<&Value> = drawn(&result)
        .iter()
        .filter(|r| r["kind"] == "cause")
        .collect();
    assert_eq!(causes.len(), 1, "{result:#}");
    let cause = causes[0];
    assert_eq!(cause["id"], format!("models-cause-{}", id_key(&key)));
    let text = cause["text"].as_str().expect("cause words");
    assert!(
        text.starts_with("Circuit open on 3 routes, last outcome server error (5xx)"),
        "{text}"
    );
    assert_eq!(cause["count"], "3 lanes");
    let mut expected: Vec<String> = HOP_MODELS.iter().map(|u| model_id(u)).collect();
    expected.insert(0, cause["id"].as_str().expect("id").to_owned());
    expected.push(model_id("claude-sonnet-4-5"));
    assert_eq!(ids_in(&result), expected, "{result:#}");
    assert_eq!(result["unused"], Value::Null, "{result:#}");
    let sonnet = model_row(&result, "claude-sonnet-4-5");
    assert_eq!(sonnet["lane_count"], "3 lanes", "{sonnet:#}");
    assert_eq!(sonnet["section"], "used", "{sonnet:#}");
    assert_eq!(result["error_cards"], 0, "{result:#}");
}

/// 1024 px at default text, for the cause line's wrap.
const MIDDLE_SCREEN: Setup = Setup {
    name: "1024 px, default text",
    width: 1024,
    font_px: 16,
};

/// The key-unusable case's cause lines as drawn in the setup's window and
/// text size.
fn key_unusable_causes_in(setup: &Setup) -> Vec<Value> {
    let window = format!("--window-size={},900", setup.width);
    let preferences = json!({ "webkit": { "webprefs": { "default_font_size": setup.font_px } } });
    let result = browser::run_case_scenario_in_profile(
        &browser::Scenario {
            name: "models-rows",
            hash: "models",
            snippets: &[MODELS_DRIVER],
            budget_ms: MODELS_BUDGET_MS,
        },
        browser::CaseServed {
            source: CaseSource::open(UiCase::KeyUnusable, FIXTURE_NOW_MS, "127.0.0.1:8787"),
            now_ms: Some(FIXTURE_NOW_MS),
        },
        &[&window],
        &preferences,
    )
    .result;
    drawn(&result)
        .iter()
        .filter(|r| r["kind"] == "cause")
        .cloned()
        .collect()
}

/// The served attention item `key` of the key-unusable case.
fn key_unusable_item(key: &str) -> Value {
    let agg = CaseSource::open(UiCase::KeyUnusable, FIXTURE_NOW_MS, "127.0.0.1:8787")
        .aggregate(FIXTURE_NOW_MS);
    agg["panels"]["attention"]["data"]["items"]
        .as_array()
        .expect("items")
        .iter()
        .find(|item| item["key"] == key)
        .unwrap_or_else(|| panic!("no item {key}: {agg:#}"))
        .clone()
}

/// A cause line names what fixes it in the form the attention item gives:
/// an API-key account whose credential is unreadable shows `Fix` and the
/// served correction as plain text, with no code element to copy; a
/// logged-out seat shows its bare login command as copyable code and no
/// correction. The correction wraps inside the cause box at 720, 1024 and
/// 1440 px and at 1440 px with 200% text. A seat whose label holds two
/// spaces in a row shows its login command with both spaces, as served.
/// Premise: the served items carry exactly one of `fix` and `remediation`
/// each, and the spaced seat's command holds the run of two spaces.
///
/// Mutation checks: drop the `item.remediation` line in modelsCauseLine ->
/// red (the API-key line has no correction); drop `white-space: pre-wrap`
/// from `.models-cause-fix` -> red (the spaced command shows one space).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_a_cause_line_shows_a_correction_as_text_and_a_login_as_code() {
    let key_item = key_unusable_item("account_unusable:#compat");
    let login_item = key_unusable_item("account_unusable:anthropic#b");
    let spaced_key = format!("account_unusable:anthropic#{SPACED_LABEL}");
    let spaced_item = key_unusable_item(&spaced_key);
    let correction = key_item["remediation"].as_str().expect("a correction");
    assert!(key_item["fix"].is_null(), "premise: {key_item:#}");
    let login = login_item["fix"].as_str().expect("a login command");
    assert!(
        login_item["remediation"].is_null(),
        "premise: {login_item:#}"
    );
    let spaced_login = spaced_item["fix"].as_str().expect("a login command");
    assert!(
        spaced_login.contains("  "),
        "premise: a run of two spaces: {spaced_item:#}"
    );

    for setup in [&FLOOR, &MIDDLE_SCREEN, &DEFAULT_TEXT, &TEXT_200] {
        let name = setup.name;
        let causes = key_unusable_causes_in(setup);
        let line = |key: &str| {
            causes
                .iter()
                .find(|c| c["id"] == format!("models-cause-{}", id_key(key)))
                .unwrap_or_else(|| panic!("{name}: no cause line for {key}: {causes:#?}"))
        };

        let keyed = line("account_unusable:#compat");
        let remediation = &keyed["remediation"];
        assert_eq!(remediation["label"], "Fix", "{name}: {keyed:#}");
        assert_eq!(remediation["text"], correction, "{name}: {keyed:#}");
        assert_eq!(
            remediation["codes"], 0,
            "{name}: no copy element: {keyed:#}"
        );
        assert_eq!(keyed["fix_code"], Value::Null, "{name}: {keyed:#}");
        assert_eq!(remediation["inside"], true, "{name}: {keyed:#}");
        assert_eq!(remediation["overflows"], false, "{name}: {keyed:#}");

        let seat = line("account_unusable:anthropic#b");
        assert_eq!(seat["fix"], login, "{name}: {seat:#}");
        assert_eq!(
            seat["fix_code"],
            json!({ "tag": "code", "tab_index": 0, "copy": true }),
            "{name}: {seat:#}"
        );
        assert_eq!(seat["remediation"], Value::Null, "{name}: {seat:#}");

        let spaced = line(&spaced_key);
        assert_eq!(
            spaced["fix_shown"],
            json!({ "text": spaced_login, "white_space": "pre-wrap" }),
            "{name}: {spaced:#}"
        );
    }
}

/// Each model's list button is named by its upstream id alone, never by a
/// `#`-joined lane key or its state words, and points at the one pane.
/// Positive control: the first model's pane is the one drawn, headed by its
/// id.
///
/// Mutation check: drop the aria-labelledby in listPaneButton -> red (the
/// name carries the state and the lane count).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_row_toggles_are_named_by_the_upstream() {
    let result = hop_case(&[MODELS_DRIVER]);

    for upstream in HOP_MODELS {
        let row = model_row(&result, upstream);
        assert_eq!(row["upstream"], upstream, "{row:#}");
        assert_eq!(row["name"], upstream, "{row:#}");
        assert_eq!(row["controls"], "models-lanes-detail", "{row:#}");
        assert_eq!(row["links"], 0, "no link inside a button: {row:#}");
    }
    assert_eq!(result["pane"]["upstream"], HOP_MODELS[0], "{result:#}");
}

/// While the seven-day per-model read has not answered, the list draws only
/// the models that read cannot move, ending in a loading entry: none of
/// them is among those the answered read moves under `No request in the
/// last 7 days`. Once the read fails (held past the page's own timeout)
/// the list draws with every model among those in use and no section
/// label. Positive control: once the read answers, two of them sit under
/// that label.
///
/// Mutation checks: hold nothing (settled count = every model) -> red (a
/// model the answered read moves is drawn while held); return an empty set
/// instead of null from modelsUsedNicknames while the read is not live ->
/// red (the unused models move after the failure).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_nothing_collapses_before_the_lanes_query_answers() {
    let held = populated(
        "models-rows",
        &[
            "window.routectlModels = { fleet: true, holdLanesQuery: true };",
            MODELS_DRIVER,
        ],
    );
    let answered = populated("models-rows", &[FLEET, MODELS_DRIVER]);

    assert_eq!(held["held"]["title"], "Model lanes", "{held:#}");
    assert_eq!(held["held"]["skeleton"], true, "{held:#}");
    let held_rows = held["held"]["rows"].as_array().expect("held rows");
    assert_eq!(
        held_rows.last().map(|r| &r["kind"]),
        Some(&json!("held")),
        "{held:#}"
    );
    let moved_later: Vec<&Value> = models_of(&answered)
        .into_iter()
        .filter(|r| r["section"] == "unused")
        .map(|r| &r["id"])
        .collect();
    let held_models: Vec<&Value> = held_rows.iter().filter(|r| r["kind"] == "model").collect();
    assert!(
        !held_models.is_empty(),
        "positive control: a model the read cannot move is drawn while held: {held:#}"
    );
    for row in held_models {
        assert_eq!(row["section"], "used", "{held:#}");
        assert!(
            !moved_later.contains(&&row["id"]),
            "`{}` is drawn while held and moved later: {held:#}",
            row["id"]
        );
    }
    let failed = &held["failed"];
    let failed_models = models_of(failed);
    assert_eq!(failed_models.len(), FLEET_MODELS, "{held:#}");
    assert!(
        failed_models.iter().all(|r| r["section"] == "used"),
        "{held:#}"
    );
    assert_eq!(failed["unused"], Value::Null, "{held:#}");
    assert_eq!(
        answered["unused"], "No request in the last 7 days",
        "{answered:#}"
    );
    let moved = models_of(&answered)
        .into_iter()
        .filter(|r| r["section"] == "unused")
        .count();
    assert_eq!(moved, 2, "{answered:#}");
}

/// The FLEET with its seven-day per-model read held for a few seconds, then
/// answered.
const FLEET_LANES_HELD: &str = "window.routectlModels = { fleet: true, lanesHoldMs: 4000 };";

/// The FLEET's cause lines: its logged-out seat and its open passthrough
/// breaker.
const FLEET_CAUSES: usize = 2;

/// While the seven-day per-model read is pending, the list draws at once
/// the cause lines /status already has and the models under them, with
/// every model before the first one that read could move, and ends in a
/// loading entry. When the read lands, everything drawn stays where it was:
/// each cause line and item has the same top and left, side by side at
/// 1440 px and stacked at 800 px. Positive controls: the read was still out
/// while the held list was read, and it brought more models (and the muted
/// section) once it answered.
///
/// Mutation checks: put back the whole-list hold (return modelsHeldList
/// whenever the read is loading) -> red (no cause line is drawn while the
/// read is held); hold nothing (settled count = every model) -> red (a model
/// the read collapses is drawn, then moves).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_cause_lines_draw_before_the_lanes_query_and_stay_put() {
    for window in ["--window-size=1440,900", "--window-size=800,900"] {
        let out = populated_with(
            "models-held-causes",
            &[FLEET_LANES_HELD, MODELS_DRIVER],
            &[window],
        );
        let (held, landed) = (&out["held"], &out["landed"]);

        assert_eq!(
            held["query_answered"], false,
            "{window}: premise, the read was out: {out:#}"
        );
        let held_rows = held["rows"].as_array().expect("held rows");
        let kinds: Vec<&str> = held_rows
            .iter()
            .map(|r| r["kind"].as_str().expect("a kind"))
            .collect();
        assert_eq!(
            kinds.iter().filter(|k| **k == "cause").count(),
            FLEET_CAUSES,
            "{window}: the cause lines are drawn while held: {out:#}"
        );
        assert_eq!(kinds.last(), Some(&"held"), "{window}: {out:#}");
        let held_models = kinds.iter().filter(|k| **k == "model").count();
        assert!(held_models > 0, "{window}: {out:#}");

        let (was, now) = (&held["places"], &landed["places"]);
        let places = was.as_object().expect("held places");
        assert!(places.len() > FLEET_CAUSES, "{window}: {out:#}");
        for (id, place) in places {
            let after = &now[id.as_str()];
            assert!(!after.is_null(), "{window}: `{id}` left the list: {out:#}");
            if id == "head" {
                assert_eq!(after, place, "{window}: the head moved: {out:#}");
                continue;
            }
            assert_kept_place(&format!("{window}: `{id}`"), place, after, &out);
        }
        assert_eq!(landed["pane"], true, "{window}: {out:#}");
        assert!(
            models_of(landed).len() > held_models,
            "{window}: positive control, the read brought more models: {out:#}"
        );
        assert!(
            models_of(landed).iter().any(|r| r["section"] == "unused"),
            "{window}: positive control, the read moved some models: {out:#}"
        );
    }
}

/// A list-and-pane setup: the browser setup and whether the pane stands
/// beside the list there (wider than 56em of the page's text).
struct PaneSetup {
    setup: &'static Setup,
    side_by_side: bool,
}

/// Half a 1920 px display at default text: list and pane side by side.
const HALF_SCREEN: Setup = Setup {
    name: "960 px, default text",
    width: 960,
    font_px: 16,
};

const HELD_PANE_SETUPS: [PaneSetup; 4] = [
    PaneSetup {
        setup: &DEFAULT_TEXT,
        side_by_side: true,
    },
    PaneSetup {
        setup: &HALF_SCREEN,
        side_by_side: true,
    },
    PaneSetup {
        setup: &FLOOR,
        side_by_side: false,
    },
    PaneSetup {
        setup: &TEXT_200,
        side_by_side: false,
    },
];

/// A scenario of the held seven-day read in the setup's window and text
/// size.
fn held_lanes_in(name: &'static str, setup: &Setup) -> Value {
    let window = format!("--window-size={},900", setup.width);
    let preferences = json!({ "webkit": { "webprefs": { "default_font_size": setup.font_px } } });
    browser::run_scenario_in_profile(
        &browser::Scenario {
            name,
            hash: "models",
            snippets: &[FLEET_LANES_HELD, MODELS_DRIVER],
            budget_ms: MODELS_BUDGET_MS,
        },
        &[&window],
        &preferences,
    )
    .result
}

fn assert_kept_place(what: &str, was: &Value, now: &Value, out: &Value) {
    for key in ["top", "left"] {
        let (a, b) = (
            was[key].as_f64().expect("a place"),
            now[key].as_f64().expect("a place"),
        );
        assert!(
            (a - b).abs() <= LAYOUT_SLACK_PX,
            "{what} {key} moved from {a} to {b}: {out:#}"
        );
    }
}

/// While the seven-day per-model read is pending and the list stands beside
/// the pane (1440 and 960 px), the pane is drawn in its own card in the
/// list's grid: the picked model's heading over the page's loading form,
/// marked busy. When the read lands its lanes replace the loading form, and
/// nothing drawn while held moves: the list's entries, the pane's box and
/// its heading keep their left and top. Stacked (720 px, and 1440 px at
/// 200% text) the list's rest lands above the pane, so any pane drawn while
/// held must equally keep its place, and the list's own loading entry
/// stands for the wait. Positive controls: the landed pane is no longer
/// busy, holds lanes and no loading form; the read was out while held.
///
/// Mutation checks: draw no pane while held (restore the `!spec.held` guard
/// in listPane) -> red (no loading pane beside the list); give the held pane
/// `grid-column: 1` -> red (it sits under the list and moves when the rest
/// lands); drop the stacked `.lp-detail--held { display: none }` -> red
/// (the stacked loading pane is pushed down when the rest lands).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_the_pane_shows_loading_while_the_lanes_query_is_held_and_stays_put() {
    for PaneSetup {
        setup,
        side_by_side,
    } in &HELD_PANE_SETUPS
    {
        let out = held_lanes_in("models-held-causes", setup);
        let name = setup.name;
        let (held, landed) = (&out["held"], &out["landed"]);
        assert_eq!(
            held["query_answered"], false,
            "{name}: premise, the read was out: {out:#}"
        );
        let (was, now) = (&held["pane_drawn"], &landed["pane_drawn"]);
        let columns = if *side_by_side { 2 } else { 1 };
        assert_eq!(
            held["grid_columns"], columns,
            "{name}: premise, the list's grid lays out {columns} column(s): {out:#}"
        );

        assert!(!now.is_null(), "{name}: the landed pane is drawn: {out:#}");
        assert_eq!(now["busy"], Value::Null, "{name}: {out:#}");
        assert_eq!(now["skeleton"], false, "{name}: {out:#}");
        assert!(
            now["lanes"].as_u64().expect("a lane count") > 0,
            "{name}: positive control, the landed pane holds lanes: {out:#}"
        );

        if *side_by_side {
            assert!(!was.is_null(), "{name}: a pane while held: {out:#}");
            assert_eq!(was["card"], true, "{name}: {out:#}");
            assert_eq!(was["in_grid"], true, "{name}: {out:#}");
            assert_eq!(was["busy"], "true", "{name}: {out:#}");
            assert_eq!(was["skeleton"], true, "{name}: {out:#}");
            assert_eq!(was["loading_text"], json!(["Loading"]), "{name}: {out:#}");
            assert_eq!(was["lanes"], 0, "{name}: {out:#}");
            assert_eq!(
                was["title"]["text"], was["current"],
                "{name}: the held pane names the shown model: {out:#}"
            );
        }
        if !was.is_null() {
            assert_eq!(
                was["title"]["text"], now["title"]["text"],
                "{name}: {out:#}"
            );
            assert_kept_place(&format!("{name}: the pane"), &was["box"], &now["box"], &out);
            assert_kept_place(
                &format!("{name}: the pane heading"),
                &was["title"]["box"],
                &now["title"]["box"],
                &out,
            );
        }

        let places = held["places"].as_object().expect("held places");
        assert!(places.len() > FLEET_CAUSES, "{name}: {out:#}");
        for (id, place) in places {
            let after = &landed["places"][id.as_str()];
            assert!(!after.is_null(), "{name}: `{id}` left the list: {out:#}");
            if id == "head" {
                assert_eq!(after, place, "{name}: the head moved: {out:#}");
                continue;
            }
            assert_kept_place(&format!("{name}: `{id}`"), place, after, &out);
        }
    }
}

/// A pick while the seven-day per-model read is held. Stacked (720 px) the
/// held pane is not displayed, so it counts as no pane: the pick marks the
/// item and draws that model's heading in the hidden pane, but the page
/// does not scroll, focus stays on the picked item, nothing is announced and
/// the pane is not set fading. Beside the list (1440 px) the held pane shows
/// the picked model's heading over the loading form, marked busy, so the
/// pick is announced as on a landed pane. Positive controls: once the read
/// lands, a stacked pick scrolls to the pane and moves focus to its heading,
/// and a pick beside the list is announced.
///
/// Mutation check: drop the not-displayed test from onListPick's pane guard
/// -> red (stacked and held, the hidden pane is set fading).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_a_pick_while_the_lanes_query_is_held_and_stacked_moves_nothing() {
    for (setup, side_by_side) in [(&FLOOR, false), (&DEFAULT_TEXT, true)] {
        let out = held_lanes_in("models-held-pick", setup);
        let name = setup.name;
        let (before, held, landed) = (&out["before"], &out["held"], &out["landed"]);
        assert_eq!(
            held["query_answered"], false,
            "{name}: premise, the read was out: {out:#}"
        );
        let target = held["target"].as_str().expect("a held target");
        assert_eq!(held["current"], json!([target]), "{name}: {out:#}");
        assert_eq!(
            held["pane_upstream"], target,
            "{name}: positive control, the pick drew its pane: {out:#}"
        );
        assert_eq!(held["pane_displayed"], side_by_side, "{name}: {out:#}");

        let landed_target = landed["target"].as_str().expect("a landed target");
        assert_eq!(landed["pane_displayed"], true, "{name}: {out:#}");
        assert_eq!(landed["fading"], true, "{name}: {out:#}");
        if side_by_side {
            assert_eq!(
                held["announce"],
                format!("Details for {target}"),
                "{name}: {out:#}"
            );
            assert_eq!(held["fading"], true, "{name}: {out:#}");
            assert_eq!(
                landed["announce"],
                format!("Details for {landed_target}"),
                "{name}: {out:#}"
            );
            continue;
        }
        assert_eq!(
            held["focus_on_target"], true,
            "{name}: focus stays on the picked item: {out:#}"
        );
        assert_eq!(held["scroll_y"], before["scroll_y"], "{name}: {out:#}");
        assert_eq!(held["announce"], before["announce"], "{name}: {out:#}");
        assert_eq!(
            held["fading"], false,
            "{name}: the hidden pane fades: {out:#}"
        );
        assert_eq!(
            landed["focused"], "models-lanes-detail-title",
            "{name}: positive control, a landed pick focuses the heading: {out:#}"
        );
        assert!(
            landed["scroll_y"].as_f64() > before["scroll_y"].as_f64(),
            "{name}: positive control, a landed pick scrolls to the pane: {out:#}"
        );
    }
}

/// A failed refresh of the seven-day per-model read keeps the muted
/// section: a model picked there stays there, its pane the same node and
/// still its pane, after the first failure and after the next round.
///
/// Mutation check: return null from modelsUsedNicknames unless the read is
/// live -> red (the failure moves every model back among those in use).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_a_failed_lanes_refresh_keeps_the_collapsed_models() {
    let result = populated("models-stale-fold", &[FLEET, MODELS_DRIVER]);

    let picked = result["picked"].as_str().expect("a picked model");
    let before = &result["before"];
    assert_eq!(
        before["unused"], "No request in the last 7 days",
        "{result:#}"
    );
    for (at, obs) in [
        ("before", before),
        ("failed_once", &result["failed_once"]),
        ("next_round", &result["next_round"]),
    ] {
        assert_eq!(obs["section"], "unused", "at {at}: {result:#}");
        assert_eq!(obs["same_pane"], true, "at {at}: {result:#}");
        assert_eq!(obs["pane_upstream"], picked, "at {at}: {result:#}");
        assert_eq!(obs["unused"], before["unused"], "at {at}: {result:#}");
    }
    assert_eq!(before["failed"], 0, "{result:#}");
    assert!(
        result["failed_once"]["failed"].as_u64() >= Some(1),
        "the lanes QUERY failed: {result:#}"
    );
}

/// A picked model's pane is the same node, still showing that model,
/// across two refreshes whose transit count moved, and the count shows each
/// round's value.
///
/// Mutation check: give the pane an id from its model in listPaneDetail
/// (`spec.id + '-detail-' + idKey(...)`) -> red (the node is replaced when
/// the pick lands, so a later read finds no pane by its id).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_a_lane_row_is_kept_across_two_refreshes() {
    let result = populated("models-kept", &[MODELS_DRIVER]);

    let rounds = result["rounds"].as_array().expect("rounds observed");
    assert_eq!(rounds.len(), 2, "{result:#}");
    let obs: Vec<&Value> = std::iter::once(&result["baseline"]).chain(rounds).collect();
    for (i, o) in obs.iter().enumerate() {
        assert_eq!(o["same_node"], true, "the pane was replaced at {i}: {o:#}");
        assert_eq!(o["upstream"], "claude-sonnet-4-5", "{o:#}");
    }
    for pair in obs.windows(2) {
        assert_ne!(pair[0]["figure"], pair[1]["figure"], "{obs:#?}");
    }
    let text = obs[2]["text"].as_str().expect("pane text");
    for part in [
        "Capabilities",
        "Changed in transit",
        "field_00",
        "other fields",
    ] {
        assert!(text.contains(part), "`{part}` in the pane: {text}");
    }
}

/// With the attention list unavailable every model still lists with its raw
/// state, each cause line says the cause is not available, and the view
/// shows no error card. A state after its lane count reads on as one phrase,
/// lower case.
///
/// Mutation checks: read `SOURCES.attention.data.items` directly in
/// modelsSection -> red (the section draws its error card); draw the state
/// with tokLabeled in modelsGroupState again -> red (`1 Credential
/// unusable`).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_rows_keep_their_raw_state_without_the_attention_list() {
    let result = populated(
        "models-rows",
        &[
            "window.routectlModels = { attentionDown: true };",
            MODELS_DRIVER,
        ],
    );

    let models = models_of(&result);
    assert_eq!(models.len(), 2, "{result:#}");
    let lines_of = |upstream: &str| strs(&model_row(&result, upstream)["state_lines"]);
    let sonnet = lines_of("claude-sonnet-4-5");
    assert_eq!(sonnet.len(), 1, "only the seat is not ok: {result:#}");
    assert!(sonnet[0].starts_with("1 credential unusable"), "{result:#}");
    let glm = lines_of("glm-5");
    assert!(
        glm[0].starts_with("1 retrying"),
        "a breaker with its retry in flight: {result:#}"
    );
    let causes: Vec<&Value> = drawn(&result)
        .iter()
        .filter(|r| r["kind"] == "cause")
        .collect();
    assert_eq!(causes.len(), 2, "{result:#}");
    for cause in causes {
        assert!(
            cause["text"]
                .as_str()
                .is_some_and(|t| t.starts_with("cause not available - ")),
            "{cause:#}"
        );
    }
    assert_eq!(result["error_cards"], 0, "{result:#}");
}

/// A model all of whose lanes are ok, one of which had its route item
/// cleared, shows how long ago on its list item, read from the attention
/// list's recovered item; with no recovered item it shows nothing of the
/// kind. The populated fixture's sonnet model has one ok lane and one whose
/// seat is unusable, so the read uses the passthrough hop's ok busy model.
///
/// Mutation check: never look up the recovered item in modelsOkState ->
/// red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_a_cleared_problem_shows_its_age() {
    let result = hop_case(&[
        "window.routectlModels = { recoveredLane: { subject: 'busy-model', minutes: 7 } };",
        MODELS_DRIVER,
    ]);
    let control = hop_case(&[MODELS_DRIVER]);

    let busy = |r: &Value| {
        model_row(r, "claude-sonnet-4-5")["state"]
            .as_str()
            .map(str::to_owned)
            .expect("the busy model")
    };
    assert_eq!(busy(&result), "OKrecovered 7 min ago", "{result:#}");
    assert_eq!(busy(&control), "OK", "{control:#}");
}

/// Transit is a heading in every lane block: exact counts beside the
/// responses checked, or `no requests checked` on a lane the wire check
/// never sampled, and never error, loss or rate. A model's only lane shows
/// its count too, as its list item does not. The sonnet model is a measured
/// lane (2 of 5) and an unmeasured seat; glm one lane, 0 of 1.
///
/// Mutation checks: draw the heading only for a model on several lanes
/// (`!isOnly &&` on the transit heading in modelsLaneRows) -> red (glm has
/// no count); drop the `transit.checked > 0` arm in modelsTransitCell ->
/// red (the seat reads `0 of 0`). Positive control: a measured lane reads
/// its counts, and its pane lists its fields.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_transit_reads_counts_or_unmeasured_and_never_a_failure_word() {
    let result = populated("models-panes", &[MODELS_DRIVER]);

    let transit_of = |lane: &Value| {
        lane["pairs"]["Changed in transit"]
            .as_str()
            .unwrap_or("")
            .to_owned()
    };
    let sonnet = pane_of(&result, "claude-sonnet-4-5");
    let glm = pane_of(&result, "glm-5");
    let sonnet_lanes = sonnet["lanes"].as_array().expect("lanes");
    let shown = [
        transit_of(&sonnet_lanes[0]),
        transit_of(&sonnet_lanes[1]),
        transit_of(&glm["lanes"][0]),
    ];
    assert_eq!(
        shown,
        ["2 of 5", "no requests checked", "0 of 1"],
        "{result:#}"
    );
    let texts: Vec<&str> = result["panes"]
        .as_array()
        .expect("panes")
        .iter()
        .map(|p| p["text"].as_str().expect("pane text"))
        .collect();
    assert!(
        texts.iter().any(|t| t.contains("field_00")),
        "positive control: the measured lane's pane lists its fields: {texts:?}"
    );
    let failure = |t: &str| {
        let lower = t.to_ascii_lowercase();
        ["error", "loss", "rate"].iter().any(|w| lower.contains(w))
    };
    for text in shown.iter().map(String::as_str) {
        assert!(!failure(text), "transit text `{text}` names a failure");
    }
    for row in models_of(&result) {
        let text = row["lane_count"].as_str().unwrap_or("");
        assert!(!failure(text), "list item `{text}` names a failure");
    }
    assert!(failure("an error rate"), "control: the matcher fires");
}

/// A nickname's link, followed from the keyboard on the default (Today)
/// range, lands on Traffic for the last seven days with the scope and model
/// applied: the address carries all three, the strip names both, the QUERY
/// Traffic sends carries them, and focus sits on the strip's heading, where
/// the next refresh leaves it.
///
/// Mutation checks: drop `state.model = String(nickname);` from
/// modelsNicknameLinks -> red (the body carries no model); drop the
/// `landFollowedLink(next);` call in syncFromLocation -> red (focus is not on
/// the heading).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_a_nickname_link_lands_on_traffic_scoped_to_it() {
    let report = browser::run_scenario_with(
        &browser::Scenario {
            name: "models-link",
            hash: "models",
            snippets: &[MODELS_DRIVER],
            budget_ms: MODELS_BUDGET_MS,
        },
        &[WIDE],
    );
    let result = &report.result;

    let address = "#traffic?range=last7d&scope=anthropic&model=sonnet";
    assert_eq!(result["href"], address);
    assert_eq!(result["hash"], address);
    assert_eq!(
        result["strip"], "Scoped to model sonnet on provider anthropic",
        "{result:#}"
    );
    let scoped = report.requests.iter().any(|r| {
        r["body"]
            .as_str()
            .and_then(|b| serde_json::from_str::<Value>(b).ok())
            .is_some_and(|b| {
                b["group_by"] == "model"
                    && b["window"] == "last7d"
                    && b["provider"] == "anthropic"
                    && b["model"] == "sonnet"
                    && b.get("bucket").is_none_or(Value::is_null)
            })
    });
    assert!(
        scoped,
        "Traffic sent the scoped body: {:#?}",
        report.requests
    );
    assert!(
        result["focused_before"]
            .as_str()
            .is_some_and(|id| id != "usage-scope-title"),
        "positive control: focus starts on the link, not the heading: {result:#}"
    );
    assert_eq!(result["focused"], "usage-scope-title", "{result:#}");
    assert_eq!(
        result["focused_text"], "Scoped to model sonnet on provider anthropic",
        "{result:#}"
    );
    assert_eq!(
        result["focused_after_refresh"], "usage-scope-title",
        "{result:#}"
    );
    assert_eq!(result["same_heading"], true, "{result:#}");
}

/// The range a nickname link carries: Today, which Models cannot show and
/// which is empty on most mornings, becomes the seven days the seven-day
/// read covers; any other range the operator picked is kept as it is.
///
/// Mutation check: drop the `today` check in modelsNicknameLinks so every
/// range becomes last7d -> red (the Week and All rows).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_a_nickname_link_keeps_the_range_except_today() {
    for (hash, range) in [
        ("models", "last7d"),
        ("models?range=week", "week"),
        ("models?range=last24h", "last24h"),
        ("models?range=all", "all"),
    ] {
        let result = browser::run_scenario_with(
            &browser::Scenario {
                name: "models-link-hrefs",
                hash,
                snippets: &[MODELS_DRIVER],
                budget_ms: MODELS_BUDGET_MS,
            },
            &[WIDE],
        )
        .result;

        let hrefs: Vec<&str> = result["hrefs"]
            .as_array()
            .expect("hrefs")
            .iter()
            .map(|h| h.as_str().expect("an href"))
            .collect();
        assert!(hrefs.len() >= 3, "`{hash}`: {result:#}");
        for href in hrefs {
            assert!(
                href.starts_with(&format!("#traffic?range={range}&scope=")),
                "`{hash}`: {href}"
            );
        }
    }
}

/// A lane's own duration and the cause line over it read one instant the
/// same way: with the attention list up, the hop models under the cause line
/// count their lane with no duration of its own (the line says it); with the
/// list down they carry one, and it is the exact words the attention item uses for the
/// same `since_ms` (the daemon's own formatter, read from its payload).
///
/// Mutation checks: format the lane duration with humanDuration -> red
/// (`5m` against `5 min`); drop the cause-item check in modelsSinceText ->
/// red (the lanes under the line repeat the duration).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_a_lane_and_its_cause_line_say_one_duration() {
    let live = hop_case(&[MODELS_DRIVER]);
    let down = hop_case(&[
        "window.routectlModels = { attentionDown: true };",
        MODELS_DRIVER,
    ]);

    let cause = drawn(&live)
        .iter()
        .find(|r| r["kind"] == "cause")
        .and_then(|r| r["text"].as_str())
        .expect("the hop cause line");
    let (_, span) = cause
        .rsplit_once(", for ")
        .unwrap_or_else(|| panic!("the cause says how long: {cause}"));
    for upstream in HOP_MODELS {
        let state = model_row(&live, upstream)["state"]
            .as_str()
            .expect("state text");
        assert_eq!(state, "1 circuit open", "{upstream} under the cause line");
        let state = model_row(&down, upstream)["state"]
            .as_str()
            .expect("state text");
        assert_eq!(state, format!("1 circuit open for {span}"), "{upstream}");
    }
}

/// The lane duration across its arms, each rounded down: seconds read as
/// under a minute, then whole minutes, whole hours, one day, whole days.
///
/// Mutation check: round minutes up (Math.ceil) in spanText -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_a_lane_duration_reads_each_span_in_whole_units() {
    let spans: [(u64, &str); 6] = [
        (30_000, "under 1 min"),
        (60_000, "1 min"),
        (419_000, "6 min"),
        (7_259_000, "2 h"),
        (129_600_000, "1 day"),
        (262_800_000, "3 days"),
    ];
    let list: Vec<String> = spans.iter().map(|(ms, _)| ms.to_string()).collect();
    let set = format!(
        "window.routectlModels = {{ attentionDown: true, spanLanes: [{}] }};",
        list.join(", ")
    );
    let snippets: &'static [&'static str] =
        Box::leak(vec![&*Box::leak(set.into_boxed_str()), MODELS_DRIVER].into_boxed_slice());

    let result = populated("models-rows", snippets);

    for (i, (_, words)) in spans.iter().enumerate() {
        let upstream = format!("span-{i}");
        let state = model_row(&result, &upstream)["state"]
            .as_str()
            .expect("state text");
        assert!(
            state.ends_with(&format!("for {words}")),
            "{upstream}: `{state}` should end in `for {words}`"
        );
    }
}

/// The seven-day per-model read describes every lane, so it never carries
/// the selection's scope: on a page scoped to one model the lanes QUERY
/// goes out without `provider` or `model`. Positive control: the address
/// scope was applied (Traffic's own body carries it).
///
/// Mutation check: mark QUERY_MODELS_SOURCE `scoped: true` -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_the_lanes_query_ignores_the_scope() {
    let report = browser::run_scenario(&browser::Scenario {
        name: "models-scope-then-lanes",
        hash: "traffic?scope=anthropic&model=sonnet",
        snippets: &[MODELS_DRIVER],
        budget_ms: MODELS_BUDGET_MS,
    });

    let bodies: Vec<Value> = report
        .requests
        .iter()
        .filter_map(|r| r["body"].as_str())
        .filter_map(|b| serde_json::from_str::<Value>(b).ok())
        .collect();
    assert!(
        bodies
            .iter()
            .any(|b| b["window"] == "today" && b["model"] == "sonnet"),
        "positive control: Traffic sent the scoped body: {bodies:#?}"
    );
    let lanes: Vec<&Value> = bodies
        .iter()
        .filter(|b| b["window"] == "last7d" && b["group_by"] == "model")
        .collect();
    assert!(!lanes.is_empty(), "the lanes QUERY went out: {bodies:#?}");
    for body in lanes {
        assert!(body.get("model").is_none(), "{body}");
        assert!(body.get("provider").is_none(), "{body}");
    }
    assert_eq!(
        report.result["models_hash"],
        "#models?scope=anthropic&model=sonnet"
    );
}

/// Each model's state reads on its list item beside its id, ahead of its
/// lane count, with no table head anywhere on the view: the problem model
/// reads its counts and an ok model `OK`.
///
/// Mutation check: put the state in the item's second line (`sub:` for
/// `side:` in modelsListRow) -> red (no state beside the id).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_state_is_the_first_column() {
    let result = populated("models-rows", &[MODELS_DRIVER]);

    assert_eq!(result["tables"], 0, "{result:#}");
    let sonnet = model_row(&result, "claude-sonnet-4-5");
    assert!(
        sonnet["state"]
            .as_str()
            .is_some_and(|t| t.starts_with("1 credential unusable")),
        "{sonnet:#}"
    );
    assert_eq!(sonnet["lane_count"], "2 lanes", "{sonnet:#}");
    let hop = hop_case(&[MODELS_DRIVER]);
    assert_eq!(
        model_row(&hop, "claude-sonnet-4-5")["state"],
        "OK",
        "{hop:#}"
    );
}

/// The models sit under one head titled like the section, the changed in
/// transit hint beside it, and the pane is the one card: the list is not
/// boxed, and the muted section is in the same list.
///
/// Mutation check: drop the `card` class from listPaneDetail -> red (the
/// pane is not a card).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_the_models_sit_in_a_card() {
    let result = populated("models-rows", &[FLEET, MODELS_DRIVER]);

    assert_eq!(result["title"], "Model lanes", "{result:#}");
    assert_eq!(result["pane_is_card"], true, "{result:#}");
    assert_eq!(
        result["unused"], "No request in the last 7 days",
        "{result:#}"
    );
    let hint = result["hint"].as_str().expect("the section hint");
    assert!(
        hint.starts_with("Changed in transit since daemon start, "),
        "{result:#}"
    );
    assert!(!hint.contains("current state"), "{result:#}");
}

/// A capability row reads plain words for the capability and verdict
/// tokens the panel sends, in sentence case: a verdict in the word map reads
/// as its words (`broken` -> `Refused`, `unknown` -> `Not yet seen`), and
/// any other verdict token reads as itself with its underscores spaced and
/// its first letter capitalized; a capability reads as the panel's label,
/// and a cell without one (these injected cells) reads as its key with its
/// underscores spaced: a non-string token reads as its string, and a
/// prefixed token (a `field` path, a `beta` flag) keeps its prefix. The raw tokens stay at the head of the row's tooltip, and a
/// refusal keeps its own mark and, in its tooltip, the value it applies.
/// A tooltip leaves out a routing action of `none`. No chip is drawn
/// anywhere on the view.
///
/// Mutation checks: drop the underscore replacement
/// from modelsSpacedToken -> red (the unknown token keeps its underscores);
/// drop `broken` from MODELS_VERDICT_WORDS and the evidence words -> red
/// (`web search` reads `Broken`); drop `String` from modelsSpacedToken -> red (no `7` row);
/// strip a leading `<word>:` in modelsSpacedToken -> red (the prefixed rows
/// lose their prefix); pass `false` for `isUnsupported` in modelsRefusalRow
/// -> red (the refusal is unmarked).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_capability_rows_read_plain_words() {
    // The field prefix is assembled at run time on both sides: the literal
    // is owned by one router module, and a scan forbids it elsewhere.
    let result = populated(
        "models-panes",
        &[
            "window.routectlModels = { extraCapabilities: [\
             { capability: 'next_gen_tool', verdict: 'half_known' },\
             { capability: 7, verdict: 'verified' },\
             { capability: ['field', 'thinking.budget_tokens'].join(':'), verdict: 'verified' },\
             { capability: 'beta:context-1m-2025-08-07', verdict: 'suspect' }] };",
            MODELS_DRIVER,
        ],
    );
    let field_token = ["field", "thinking.budget_tokens"].join(":");
    let field_name = ["field", "thinking.budget tokens"].join(":");
    let beta_key =
        routectl_router::beta_capability_key("context-1m-2025-08-07").expect("a well-formed flag");

    let caps: Vec<&Value> = result["panes"]
        .as_array()
        .expect("panes")
        .iter()
        .flat_map(|p| p["caps"].as_array().expect("capability rows"))
        .collect();
    let cap = |name: &str, verdict: &str| {
        caps.iter()
            .find(|c| c["name"] == name && c["verdict"] == verdict)
            .unwrap_or_else(|| panic!("a `{name}` / `{verdict}` row: {caps:#?}"))
    };
    for (case, name, verdict, title) in [
        (
            "an unknown token",
            "next gen tool",
            "Half known",
            "next_gen_tool - half_known".to_owned(),
        ),
        (
            "a non-string token",
            "7",
            "Works",
            "7 - verified".to_owned(),
        ),
        (
            "a field path",
            field_name.as_str(),
            "Works",
            format!("{field_token} - verified"),
        ),
        (
            "a beta flag",
            beta_key.as_str(),
            "Maybe ignored",
            format!("{beta_key} - suspect"),
        ),
    ] {
        let found = cap(name, verdict);
        assert_eq!(
            found["title"], title,
            "{case}: the action `none` is left out"
        );
    }
    let refusal = caps
        .iter()
        .find(|c| {
            c["title"]
                .as_str()
                .is_some_and(|t| t.starts_with("web_search - broken"))
        })
        .unwrap_or_else(|| panic!("the web_search refusal row: {caps:#?}"));
    assert_eq!(refusal["name"], "Web search", "{refusal:#}");
    assert_eq!(refusal["verdict"], "Refused", "{refusal:#}");
    assert_eq!(refusal["unsupported"], true, "{refusal:#}");
    for c in &caps {
        for part in ["name", "verdict"] {
            let text = c[part].as_str().expect("row text");
            assert!(!text.contains('_'), "a raw token on a row: {c:#}");
            assert_ne!(text, "Unknown", "an unknown result reads raw: {c:#}");
            assert_ne!(text, "Not yet seen", "an unseen capability is a row: {c:#}");
        }
    }
    assert_eq!(result["chips"], 0, "no chip on the view: {result:#}");
}

const CAPS_EXTRA: &str = "window.routectlModels = { extraCapabilities: [\
     { capability: 'a_much_longer_capability_name', verdict: 'verified' },\
     { capability: 'x', verdict: 'broken' }] };";

/// The seven capabilities each lane is sent, in the populated fixture, by
/// key.
const SEVEN_CAPABILITIES: [&str; 7] = [
    "web_search",
    "computer_use",
    "structured_output",
    "prompt_caching",
    "thinking",
    "reasoning_replay",
    "forced_tool_choice",
];

/// The capability keys a lane's `N not yet seen` line stands for, from its
/// tooltip; empty with no line.
fn unseen_keys(lane: &Value) -> Vec<String> {
    lane["unseen"]
        .as_array()
        .expect("the unseen lines")
        .iter()
        .flat_map(|u| strs(&u["keys"]).into_iter().map(str::to_owned))
        .collect()
}

/// Every lane block draws its own capability rows, one seen capability per
/// row in two aligned columns: each row on its own line, every name cell
/// ending at one right edge and every verdict starting at one left edge
/// past it. Every lane accounts for all seven capabilities: each seen one
/// is a row, the rest are the lane's one `N not yet seen` line. A
/// capability name is words, so it is in the UI sans; a field path is
/// copied, so it is in monospace. No chip draws and no comma joins
/// capabilities. Positive control: the names differ in length (the
/// longest is three times the shortest), a lane lists changed fields, and
/// the comma counter counts a comma-joined value with or without a space
/// and not a grouped figure.
///
/// Mutation checks: drop the `modelsIsUnseen` skip in modelsLaneRows -> red
/// (a capability counted twice); drop the modelsUnseenRow line and draw
/// every cell as a row (the old form) -> red (a `not yet seen` row); count
/// only commas followed by a space in joiningCommas -> red (the no-space
/// control).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_capabilities_are_one_aligned_row_each_per_lane() {
    let result = populated("models-caps", &[CAPS_EXTRA, MODELS_DRIVER]);

    assert_eq!(
        result["comma_controls"],
        json!({
            "search,thinking": 1,
            "web search, thinking": 1,
            "4,096 tokens": 0,
            "1,234,567": 0,
        }),
        "positive control: the comma counter"
    );

    let lanes = result["lanes"].as_array().expect("lane blocks");
    assert!(lanes.len() >= 3, "several lanes: {result:#}");
    let px = |v: &Value, part: &str, side: &str| {
        v[part][side]
            .as_f64()
            .unwrap_or_else(|| panic!("{part}.{side}: {v:#}"))
    };
    let mut saw_paths = false;
    let mut saw_unseen = false;
    for lane in lanes {
        assert_eq!(lane["cap_blocks"], 1, "one heading per lane: {lane:#}");
        assert_eq!(lane["chips"], 0, "{lane:#}");
        assert_eq!(lane["commas"], 0, "{lane:#}");
        let rows = lane["caps"].as_array().expect("capability rows");
        let names: Vec<&str> = rows
            .iter()
            .map(|r| r["name"].as_str().expect("a name"))
            .collect();
        let unseen = unseen_keys(lane);
        saw_unseen |= !unseen.is_empty();
        assert!(
            rows.iter().all(|r| r["value"] != "Not yet seen"),
            "an unseen capability drawn as its own row: {lane:#}"
        );
        let lines = lane["unseen"].as_array().expect("the unseen lines");
        assert!(lines.len() <= 1, "one line per lane: {lane:#}");
        if let Some(line) = lines.first() {
            assert_eq!(
                line["text"],
                format!("{} not yet seen", unseen.len()),
                "{lane:#}"
            );
        }
        for cap in SEVEN_CAPABILITIES {
            let label = routectl_router::capability_label(cap);
            let counted = usize::from(names.contains(&label.as_str()))
                + usize::from(unseen.iter().any(|k| k == cap));
            assert_eq!(
                counted, 1,
                "`{cap}` once, as a row or in the line: {lane:#}"
            );
        }
        let lengths: Vec<usize> = names.iter().map(|n| n.len()).collect();
        let longest = lengths.iter().copied().max().unwrap_or(0);
        let shortest = lengths.iter().copied().min().unwrap_or(0);
        assert!(longest >= 3 * shortest, "positive control: {lane:#}");
        let name_right = px(&rows[0], "name_box", "right");
        let value_left = px(&rows[0], "value_box", "left");
        assert!(value_left > name_right, "two columns: {lane:#}");
        let mut last_top = f64::MIN;
        for row in rows {
            assert!(
                (px(row, "name_box", "right") - name_right).abs() < 0.5,
                "name column edge: {lane:#}"
            );
            assert!(
                (px(row, "value_box", "left") - value_left).abs() < 0.5,
                "verdict column edge: {lane:#}"
            );
            let top = px(row, "row_box", "top");
            assert!(top > last_top, "one row per line: {lane:#}");
            last_top = px(row, "row_box", "bottom") - 0.5;
        }
        if let Some(paths) = lane["paths"].as_array().filter(|p| !p.is_empty()) {
            saw_paths = true;
            let (cap, path) = (
                rows[0]["font_family"].as_str().unwrap_or(""),
                paths[0]["font_family"].as_str().unwrap_or(""),
            );
            assert!(
                cap.contains("sans-serif") && !cap.contains("monospace"),
                "{lane:#}"
            );
            assert!(path.contains("monospace"), "{lane:#}");
        }
    }
    assert!(
        saw_paths,
        "positive control: a lane lists changed fields: {result:#}"
    );
    assert!(saw_unseen, "a `not yet seen` line is drawn: {result:#}");
    let ids: std::collections::BTreeSet<&str> = lanes
        .iter()
        .map(|l| l["id"].as_str().expect("a lane id"))
        .collect();
    assert_eq!(
        ids.len(),
        lanes.len(),
        "each lane its own block: {result:#}"
    );
}

/// A nickname link in the pane reads at regular weight with no underline
/// at rest; keyboard focus underlines it and draws the 2px focus ring.
///
/// Mutation checks: drop `font-weight: 400;` from `.models-link` -> red
/// (600, the panel value's weight); drop `text-decoration: none;` -> red
/// (underlined at rest); drop `.models-link:focus-visible` from the
/// underline rule -> red (no underline on focus).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_nickname_links_are_light_at_rest() {
    let link = populated("models-link-look", &[MODELS_DRIVER]);

    assert_eq!(link["weight"], "400", "{link:#}");
    assert_eq!(link["decoration"], "none", "{link:#}");
    assert_eq!(link["focus_visible"], true, "{link:#}");
    assert_eq!(link["focus_decoration"], "underline", "{link:#}");
    assert_eq!(link["focus_outline"], "solid 2px", "{link:#}");
}

/// A lane with no capability cell draws a faint dash beside its
/// Capabilities heading, and a screen reader is handed the word: Chrome's
/// computed name reads `none`. Positive control: the pane read is the first model's, and
/// it holds one dash per lane.
///
/// Mutation checks: append the word as plain text instead of hidden text in
/// modelsAbsent -> red (the shown text is the word); drop the hidden word
/// -> red (the name is `-`); drop `mag-zero` from modelsAbsent -> red (a
/// dash in the text color).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_an_absent_value_draws_a_dash_and_reads_its_word() {
    let result = populated(
        "models-absent",
        &[
            "window.routectlModels = { noCapabilities: true };",
            MODELS_DRIVER,
        ],
    );

    assert_eq!(result["upstream"], "claude-sonnet-4-5", "{result:#}");
    let absent = result["absent"].as_array().expect("absent values");
    assert_eq!(absent.len(), 2, "one per lane: {result:#}");
    for a in absent {
        assert_eq!(a["shown"], "-", "{a:#}");
        assert_eq!(a["name"], "none", "{a:#}");
        assert_eq!(a["color"], result["faint"], "{a:#}");
    }
}

fn px(v: &Value, part: &str, side: &str) -> f64 {
    v[part][side]
        .as_f64()
        .unwrap_or_else(|| panic!("no {part}.{side}: {v:#}"))
}

/// At 1024 px on the passthrough hop every model's pane fits beside the
/// list: it ends inside the window, scrolls nothing sideways, every row's
/// value (the changed-in-transit counts among them) ends inside it, and the
/// page does not scroll sideways either. Positive control: the window is
/// 1024 px, all four models' panes were read, and a count row was among
/// them.
///
/// Mutation check: give `.lp` the columns `var(--col-list) 60rem` -> red
/// (the pane runs past the window).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_changed_in_transit_fits_the_pane_at_1024() {
    let out = browser::run_case_scenario_with(
        &browser::Scenario {
            name: "models-panels",
            hash: "models",
            snippets: &[MODELS_DRIVER],
            budget_ms: MODELS_BUDGET_MS,
        },
        browser::CaseServed {
            source: CaseSource::open(UiCase::PassthroughHop, FIXTURE_NOW_MS, "127.0.0.1:8787"),
            now_ms: Some(FIXTURE_NOW_MS),
        },
        &["--window-size=1024,900"],
    )
    .result;

    assert_eq!(out["inner_width"], 1024, "{out:#}");
    assert_eq!(out["page_scrolls_sideways"], false, "{out:#}");
    let panels = out["panels"].as_array().expect("panes");
    assert_eq!(panels.len(), 4, "four models: {out:#}");
    let mut counts = 0;
    for panel in panels {
        let right = px(panel, "pane_box", "right");
        assert!(right <= 1024.0, "a pane runs past the window: {panel:#}");
        assert_eq!(panel["pane_scrolls_sideways"], false, "{panel:#}");
        for lane in panel["lanes"].as_array().expect("lanes") {
            for row in lane["rows"].as_array().expect("rows") {
                counts += usize::from(row["is_count"] == true && row["has_value"] == true);
                assert!(
                    px(row, "value_box", "right") <= right,
                    "a value runs out of the pane: {row:#}"
                );
            }
        }
    }
    assert!(counts > 0, "positive control: a count row: {out:#}");
}

/// A window size and default text size a Models panel check runs at.
const MODELS_PANEL_SETUPS: [(&str, &str, u32); 3] = [
    ("1440 px, default text", "--window-size=1440,987", 16),
    ("720 px, default text", "--window-size=720,987", 16),
    ("1440 px, 200% text", "--window-size=1440,987", 32),
];

fn models_panels_at(window: &str, font_px: u32) -> Value {
    let preferences = json!({ "webkit": { "webprefs": { "default_font_size": font_px } } });
    let out = browser::run_scenario_in_profile(
        &browser::Scenario {
            name: "models-panels",
            hash: "models",
            snippets: &[FLEET, MODELS_DRIVER],
            budget_ms: MODELS_BUDGET_MS,
        },
        &[window],
        &preferences,
    )
    .result;
    assert_eq!(
        out["root_font_px"].as_f64(),
        Some(f64::from(font_px)),
        "{out:#}"
    );
    out
}

fn edge(b: &Value, k: &str) -> f64 {
    b[k].as_f64().unwrap_or_else(|| panic!("no `{k}` in {b:#}"))
}

fn spread(xs: &[f64]) -> f64 {
    xs.iter().copied().fold(f64::MIN, f64::max) - xs.iter().copied().fold(f64::MAX, f64::min)
}

/// Every model's pane draws its lane blocks on one set of columns: every
/// lane's entry name starts at one x, every row's name at one x, every
/// value at one left edge and every count at one right edge, through every
/// lane of the pane, a lane with changed fields or without. A value never
/// starts before its name ends. At 720 px, 1440 px and 200% text every pane
/// stays inside the window without scrolling sideways, and the page never
/// scrolls sideways. Positive control: one lane has changed fields and
/// another has none, and one model has two lanes.
///
/// Mutation check: give `.models-lane-rows` the columns `max-content
/// max-content` in place of `subgrid` -> red (each lane sizes its own name
/// column, so its values start at its own x).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_every_lane_block_in_the_pane_shares_one_value_edge() {
    for (at, window, font_px) in MODELS_PANEL_SETUPS {
        let out = models_panels_at(window, font_px);
        assert_eq!(out["page_scrolls_sideways"], false, "{at}: {out:#}");
        let width = out["inner_width"].as_f64().expect("the window width");
        let panels = out["panels"].as_array().expect("panels");
        let lanes_of = |p: &Value| p["lanes"].as_array().expect("lanes").clone();
        let has_paths = |l: &Value| {
            l["rows"]
                .as_array()
                .expect("rows")
                .iter()
                .any(|r| r["name"].as_str().is_some_and(|n| n.starts_with('/')))
        };
        let all: Vec<Value> = panels.iter().flat_map(lanes_of).collect();
        assert!(
            all.iter().any(has_paths)
                && all.iter().any(|l| !has_paths(l))
                && panels.iter().any(|p| lanes_of(p).len() >= 2),
            "positive control: {at}: {out:#}"
        );
        let lane_lefts: Vec<f64> = all.iter().map(|l| edge(&l["label_box"], "left")).collect();
        assert!(
            spread(&lane_lefts) < 1.0,
            "{at}: entry names at {lane_lefts:?}"
        );
        for panel in panels {
            assert!(
                edge(&panel["pane_box"], "right") <= width + 1.0,
                "{at}: a pane runs past the window: {panel:#}"
            );
            assert_eq!(panel["pane_scrolls_sideways"], false, "{at}: {panel:#}");
            let (mut names, mut values, mut counts) = (vec![], vec![], vec![]);
            for lane in lanes_of(panel) {
                for row in lane["rows"].as_array().expect("rows") {
                    names.push(edge(&row["name_box"], "left"));
                    if row["has_value"] != true {
                        continue;
                    }
                    if row["is_count"] == true {
                        counts.push(edge(&row["value_box"], "right"));
                    } else {
                        values.push(edge(&row["value_box"], "left"));
                    }
                    assert!(
                        edge(&row["shown_box"], "left") >= edge(&row["name_box"], "right"),
                        "{at}: a value starts inside its name: {row:#}"
                    );
                }
            }
            for (what, xs) in [
                ("row names", &names),
                ("values", &values),
                ("counts", &counts),
            ] {
                assert!(
                    spread(xs) < 1.0,
                    "{at}: {}: {what} at {xs:?}",
                    panel["upstream"]
                );
            }
        }
    }
}

/// The sizes a Models word check runs at.
const MODELS_WORD_SETUPS: [(&str, &str, u32); 4] = [
    ("720 px, default text", "--window-size=720,987", 16),
    ("1024 px, default text", "--window-size=1024,987", 16),
    ("1440 px, default text", "--window-size=1440,987", 16),
    ("1440 px, 200% text", "--window-size=1440,987", 32),
];

/// The longest model id of the dense case: a Bedrock id.
const DENSE_LONGEST_ID: &str = "anthropic.claude-sonnet-4-5-20250929-v1:0";

/// The longest changed-field path of the dense case.
const DENSE_LONGEST_PATH: &str = "/usage/cache_creation/ephemeral_1h_input_tokens";

/// On the dense case, every model picked in turn, no capability name,
/// verdict, model id, nickname or changed-field path on Models is split
/// across two lines inside a word, in the list or in the pane: a name or a
/// verdict moves to a new line only at a space, a model id only after a dot
/// or a colon (never at a hyphen), a path only after a slash or an
/// underscore. A split is read per character: two neighbouring characters,
/// neither a space nor an allowed break, whose boxes sit on different
/// lines. The longest id ends inside its list item and the page never
/// scrolls sideways. At 720 px the longest path does wrap, onto more than
/// one line, so the no-split reading covers a path that moved to a new
/// line. Positive control: every kind is drawn, and the longest id is the
/// Bedrock one.
///
/// Mutation checks: drop `white-space: nowrap` from `.models-piece` -> red
/// (a model id splits at a hyphen); put `overflow-wrap: anywhere` on
/// `.models-cap-name` -> red at 200% text (a capability splits); set
/// `MODELS_PATH_BREAKS = ''` -> red at 720 px (the longest path is one
/// unbreakable piece on one line).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_words_wrap_only_at_spaces_on_the_dense_case() {
    for (at, window, font_px) in MODELS_WORD_SETUPS {
        let preferences = json!({ "webkit": { "webprefs": { "default_font_size": font_px } } });
        let out = browser::run_case_scenario_in_profile(
            &browser::Scenario {
                name: "models-words",
                hash: "models",
                snippets: &[MODELS_DRIVER],
                budget_ms: 80_000,
            },
            browser::CaseServed {
                source: CaseSource::open(UiCase::Dense, FIXTURE_NOW_MS, "127.0.0.1:8787"),
                now_ms: Some(FIXTURE_NOW_MS),
            },
            &[window],
            &preferences,
        )
        .result;

        assert_eq!(
            out["root_font_px"].as_f64(),
            Some(f64::from(font_px)),
            "{at}: {out:#}"
        );
        for kind in ["capability", "verdict", "model", "nickname", "path"] {
            let read = &out["kinds"][kind];
            assert!(
                read["drawn"].as_u64() >= Some(1),
                "positive control: {at}: no {kind} drawn: {out:#}"
            );
            assert_eq!(
                read["broken"],
                json!([]),
                "{at}: a {kind} splits inside a word: {out:#}"
            );
        }
        assert_eq!(out["page_scrolls_sideways"], false, "{at}: {out:#}");
        let longest = &out["longest_id"];
        assert_eq!(longest["text"], DENSE_LONGEST_ID, "{at}: {out:#}");
        let right = longest["right"].as_f64().expect("its right edge");
        let item = longest["item_right"].as_f64().expect("its item's edge");
        assert!(
            right <= item + 1.0,
            "{at}: the longest id runs out of its item: {out:#}"
        );
        let path = &out["longest_path"];
        assert_eq!(path["text"], DENSE_LONGEST_PATH, "{at}: {out:#}");
        if window == "--window-size=720,987" && font_px == 16 {
            assert!(
                path["lines"].as_u64() > Some(1),
                "{at}: the longest path wraps: {out:#}"
            );
        }
    }
}

/// The fewest characters a long model id's last line may hold.
const ID_TAIL_MIN: usize = 4;

/// A long model id never ends on a line of three characters or fewer: on
/// the dense case its longest id (`anthropic.claude-sonnet-4-5-20250929-v1:0`),
/// in the list and as the pane's title, is squeezed to every width from 4
/// characters to its own length, as a narrow column or 200% text squeezes
/// it, and at every width that wraps it the last line holds at least four
/// characters, the `0` kept with the `v1:` before it. The text is the id
/// exactly. Positive controls: both places wrap at some width, and the
/// squeeze reaches widths narrower than the id's segment before the colon,
/// where a break after the colon would leave the `0` alone.
///
/// Mutation check: set `MODELS_SHORT_TAIL = 0` -> red (a lone `0`).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_long_id_never_ends_on_a_short_line() {
    let set: &'static str =
        Box::leak(format!("window.routectlLongId = '{DENSE_LONGEST_ID}';").into_boxed_str());
    let out = case_named(
        UiCase::Dense,
        "models-id-tail",
        Box::leak(vec![set, MODELS_DRIVER].into_boxed_slice()),
    );

    assert_eq!(out["list_text"], DENSE_LONGEST_ID, "{out:#}");
    assert_eq!(out["pane_text"], DENSE_LONGEST_ID, "{out:#}");
    let before_colon = DENSE_LONGEST_ID
        .rsplit_once('.')
        .and_then(|(_, rest)| rest.rsplit_once(':'))
        .map_or(0, |(head, _)| head.len() + 1);
    for place in ["list", "pane"] {
        let widths = out[place].as_array().expect("squeezed widths");
        assert!(
            !widths.is_empty(),
            "positive control: {place} wraps: {out:#}"
        );
        let narrowest = widths
            .iter()
            .filter_map(|at| at["width_ch"].as_u64())
            .min()
            .unwrap_or(u64::MAX);
        assert!(
            narrowest < before_colon as u64,
            "positive control: {place} squeezed past `...v1:`: {out:#}"
        );
        for at in widths {
            let lines = strs(&at["lines"]);
            assert_eq!(lines.concat(), DENSE_LONGEST_ID, "{place}: {at:#}");
            let tail = lines.last().expect("a last line").len();
            assert!(
                tail >= ID_TAIL_MIN,
                "{place} at {}ch ends on `{}`: {at:#}",
                at["width_ch"],
                lines.last().expect("a last line")
            );
        }
    }
}

/// On the dense case at 1024 and 1440 px, every list item's state sits in
/// one column: its right edge at one x for every row, and level with the
/// first line of the model id, also on a row whose id wraps. Positive
/// control: at least one id takes more than one line.
///
/// Mutation check: lay `.lp-item` out as a wrapping flex row again -> red
/// (a long id pushes its state onto a line of its own).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_every_state_shares_one_column_on_the_dense_case() {
    for window in ["--window-size=1024,987", "--window-size=1440,987"] {
        let out = case_scenario_at(UiCase::Dense, "models-state-column", window);
        let items = out["items"].as_array().expect("items read");
        assert!(items.len() >= 10, "{window}: dense items drawn: {out:#}");
        assert!(
            items.iter().any(|i| i["name_lines"].as_u64() > Some(1)),
            "{window}: positive control: no id wraps: {out:#}"
        );
        let right = items[0]["side_right"].as_f64().expect("a right edge");
        for item in items {
            let f = |k: &str| item[k].as_f64().unwrap_or_else(|| panic!("{k}: {item:#}"));
            assert!(
                (f("side_right") - right).abs() < 1.0,
                "{window}: a state leaves the column: {item:#}"
            );
            assert!(
                f("side_top") < f("name_line_bottom") && f("side_bottom") > f("name_line_top"),
                "{window}: a state is off the id's first line: {item:#}"
            );
        }
    }
}

fn case_scenario_at(case: UiCase, name: &'static str, window: &str) -> Value {
    browser::run_case_scenario_with(
        &browser::Scenario {
            name,
            hash: "models",
            snippets: &[MODELS_DRIVER],
            budget_ms: MODELS_BUDGET_MS,
        },
        browser::CaseServed {
            source: CaseSource::open(case, FIXTURE_NOW_MS, "127.0.0.1:8787"),
            now_ms: Some(FIXTURE_NOW_MS),
        },
        &[window],
    )
    .result
}

// ---- the fleet: one row per model -----------------------------------------

fn fleet(extra: &'static str) -> Value {
    populated(
        "models-fleet",
        Box::leak(vec![extra, MODELS_DRIVER].into_boxed_slice()),
    )
}

/// The FLEET's lanes as the driver builds them: `(upstream, entry, state)`.
/// Mirrors the FLEET table in page_browser_models_driver.js; the first test
/// below checks every one is drawn under its model.
const FLEET_LANES: [(&str, &str, &str); 20] = [
    ("claude-fable-5-2", "anthropic-a", "ok"),
    ("claude-fable-5-2", "anthropic-b", "credential_unusable"),
    ("claude-fable-5-2", "anthropic-c", "rate_limited"),
    ("claude-fable-5-2", "anthropic-d", "quantum_parked"),
    ("claude-fable-5-2", "anthropic-e", "ok"),
    ("claude-fable-5-2", "pt", "breaker_open"),
    ("claude-opus-5-5", "anthropic-a", "ok"),
    ("claude-opus-5-5", "anthropic-b", "ok"),
    ("claude-opus-5-5", "anthropic-c", "ok"),
    ("claude-opus-5-5", "anthropic-d", "ok"),
    ("claude-opus-5-5", "pt", "ok"),
    ("claude-haiku-5-5", "anthropic-a", "ok"),
    ("claude-haiku-5-5", "pt", "breaker_open"),
    ("gpt-5.6-sol", "codex", "ok"),
    ("claude-next", "anthropic-a", "breaker_retrying"),
    ("claude-mystery", "anthropic-a", "quantum_parked"),
    ("claude-sonnet-5", "anthropic-a", "ok"),
    ("claude-sonnet-5", "anthropic-b", "ok"),
    ("claude-sonnet-5", "pt", "ok"),
    ("gemini-3-pro", "gem", "ok"),
];

/// One item per model: no upstream is on two items, and every lane is in
/// its model's pane, labelled by its entry, in lane order. Models sort worst
/// lane state first, a token the page has no words for ranking worst, then
/// by upstream, except that haiku gathers under the cause line fable
/// opened; the two models no lane of which carried a request sit under the
/// muted label at the end, and opus, whose passthrough lane did, stays
/// whole among the models in use though its seats did not.
///
/// Mutation checks: group by `lane` in modelsGroups -> red (20 items, not
/// 8); move a model when any lane would (`some` for `every` in
/// modelsGroupIsUnused) -> red (fable, haiku and opus move); rank an
/// unknown token as ok (MODELS_UNKNOWN_RANK = 0) -> red (claude-mystery
/// sorts after claude-next).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_one_row_per_model_with_every_lane_under_it() {
    let result = fleet(FLEET);

    let models = models_of(&result);
    let mut seen = std::collections::BTreeSet::new();
    for row in &models {
        let upstream = row["upstream"].as_str().expect("an upstream");
        assert!(
            seen.insert(upstream),
            "`{upstream}` on two items: {result:#}"
        );
    }
    assert_eq!(models.len(), FLEET_MODELS, "{result:#}");
    for (upstream, entry, _) in FLEET_LANES {
        let pane = pane_of(&result, upstream);
        let labels: Vec<&str> = pane["lanes"]
            .as_array()
            .expect("lanes")
            .iter()
            .map(|l| l["label"].as_str().expect("a lane label"))
            .collect();
        assert!(
            labels.contains(&entry),
            "{upstream} lacks {entry}: {pane:#}"
        );
        let mut sorted = labels.clone();
        sorted.sort_unstable();
        assert_eq!(labels, sorted, "{upstream}: lanes by lane: {pane:#}");
        let n = FLEET_LANES.iter().filter(|l| l.0 == upstream).count();
        let words = if n == 1 { "lane" } else { "lanes" };
        assert_eq!(
            model_row(&result, upstream)["lane_count"],
            format!("{n} {words}"),
            "{result:#}"
        );
    }
    let section = |name: &str| -> Vec<&str> {
        models
            .iter()
            .filter(|r| r["section"] == name)
            .map(|r| r["upstream"].as_str().expect("an upstream"))
            .collect()
    };
    assert_eq!(
        section("used"),
        [
            "claude-fable-5-2",
            "claude-haiku-5-5",
            "claude-mystery",
            "claude-next",
            "claude-opus-5-5",
            "gpt-5.6-sol",
        ],
        "{result:#}"
    );
    assert_eq!(
        section("unused"),
        ["claude-sonnet-5", "gemini-3-pro"],
        "{result:#}"
    );
    assert_eq!(
        result["unused"], "No request in the last 7 days",
        "{result:#}"
    );
}

/// The six-lane fable model, two ok lanes beside a broken seat, a rate
/// limit, an unknown state token and an open passthrough breaker: its list
/// item counts each state that is not ok, worst first, the unknown token raw,
/// and no ok lane; a lane no cause line names (the unknown token, the rate
/// limit) is named under its state's count. The Models tab badge and Doctor's lane figure both
/// equal the fleet's lanes not ok, counted over raw lanes, and Doctor's
/// problem count is its distinct causes.
///
/// Mutation checks: count the badge over grouped rows (modelProblemLanes
/// counting modelsGroups(rows) whose rank is above ok) -> red (4, not 7);
/// show only the worst state on the list item (`counts.slice(0, 1)` in
/// modelsGroupState) -> red; never name an unlisted lane (drop the
/// modelsUnlistedLane append) -> red (no `anthropic-d` line).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_a_mixed_model_names_every_lane_not_ok_and_counts_stay_lanes() {
    let result = fleet(FLEET);

    let fable = model_row(&result, "claude-fable-5-2");
    assert_eq!(
        strs(&fable["state_lines"]),
        [
            "1 quantum_parked",
            "anthropic-d",
            "1 credential unusable",
            "1 circuit open",
            "1 rate limited",
            "anthropic-c",
        ],
        "{fable:#}"
    );
    assert_eq!(fable["lane_count"], "6 lanes", "{fable:#}");
    let not_ok = FLEET_LANES.iter().filter(|l| l.2 != "ok").count();
    assert_eq!(not_ok, 7, "premise: the fleet's lanes not ok");
    assert_eq!(result["models_badge"], "7", "{result:#}");
    assert_eq!(result["doctor_lanes"], "7", "{result:#}");
    assert_eq!(
        result["doctor_count"], "2",
        "two distinct causes: {result:#}"
    );
}

/// A model on five lanes, a model on one lane and a model with one broken
/// lane. The five-lane opus pane holds five lane blocks, each with its own
/// state, nickname link scoped to its own entry, account and transit; its
/// item is `OK`. The one-lane codex model's link is in its pane, with its
/// account; its block leaves out only the state its item shows. Haiku's
/// item names its broken passthrough lane and nothing else. The gemini
/// lane, on its provider entry's own key, names no account: the block's
/// title already names the entry (codex and pt show the account).
///
/// No row reads `-`; changed in transit reads its counts where responses
/// were checked and `no requests checked` where none were. No lane draws a
/// `Refuses` heading, a lane with a learned refusal included: the refusal
/// is its capability's own row.
///
/// Mutation checks: pass `false` for `isOnly` in modelsPane (always draw
/// the state) -> red (codex's lane repeats its state); make
/// modelsUsesOwnKey return false -> red (gem lists `#gem`).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_five_lanes_one_lane_and_one_broken_lane() {
    let result = fleet(FLEET);

    let opus = model_row(&result, "claude-opus-5-5");
    assert_eq!(opus["state"], "OK", "{opus:#}");
    assert_eq!(opus["lane_count"], "5 lanes", "{opus:#}");
    assert_eq!(opus["links"], 0, "no link in an item: {opus:#}");
    let lanes = pane_of(&result, "claude-opus-5-5")["lanes"]
        .as_array()
        .expect("lanes");
    assert_eq!(lanes.len(), 5, "{result:#}");
    for lane in lanes {
        let keys: Vec<&str> = lane["pairs"]
            .as_object()
            .expect("pairs")
            .keys()
            .map(String::as_str)
            .collect();
        for key in ["State", "Model", "Account"] {
            assert!(keys.contains(&key), "`{key}` in {lane:#}");
        }
        assert!(
            !keys.contains(&"Refuses"),
            "no refusal, no heading: {lane:#}"
        );
        let measured = lane["label"] == "anthropic-a" || lane["label"] == "pt";
        assert_eq!(
            lane["pairs"]["Changed in transit"] != "no requests checked",
            measured,
            "counts only where checked: {lane:#}"
        );
        assert!(
            lane["pairs"]
                .as_object()
                .expect("pairs")
                .values()
                .all(|v| v != "-"),
            "no dash pair: {lane:#}"
        );
        assert_eq!(lane["pairs"]["State"], "OK", "{lane:#}");
        assert_eq!(lane["names"].as_array().map(Vec::len), Some(1), "{lane:#}");
    }
    let pt = lanes
        .iter()
        .find(|l| l["label"] == "pt")
        .expect("the passthrough lane");
    assert_eq!(strs(&pt["names"]), ["pt-opus"], "{pt:#}");
    assert_eq!(pt["pairs"]["Account"], "client credential", "{pt:#}");
    assert_eq!(pt["pairs"]["Changed in transit"], "0 of 4");

    let refused = fleet("window.routectlModels = { fleet: true, fleetRefusal: true };");
    let refused_pt = pane_of(&refused, "claude-opus-5-5")["lanes"]
        .as_array()
        .expect("lanes")
        .iter()
        .find(|l| l["label"] == "pt")
        .cloned()
        .expect("the passthrough lane");
    assert!(
        !strs(&refused_pt["heads"]).contains(&"Refuses"),
        "no refuses heading in the opened panel: {refused_pt:#}"
    );
    assert!(
        strs(&refused_pt["groups"]["Capabilities"]).contains(&"Web search Refused"),
        "positive control: the refusal is its capability's row: {refused_pt:#}"
    );

    let codex = model_row(&result, "gpt-5.6-sol");
    assert_eq!(codex["lane_count"], "1 lane", "{codex:#}");
    let only = &pane_of(&result, "gpt-5.6-sol")["lanes"][0];
    assert_eq!(only["label"], "codex", "{only:#}");
    assert_eq!(strs(&only["names"]), ["codex-sol"], "{only:#}");
    let keys: Vec<&String> = only["pairs"].as_object().expect("pairs").keys().collect();
    assert_eq!(
        keys,
        ["Account", "Capabilities", "Changed in transit", "Model"],
        "{only:#}"
    );

    let haiku = model_row(&result, "claude-haiku-5-5");
    assert_eq!(strs(&haiku["state_lines"]), ["1 circuit open"], "{haiku:#}");

    let gem = model_row(&result, "gemini-3-pro");
    assert_eq!(gem["section"], "unused", "{gem:#}");
    let own = &pane_of(&result, "gemini-3-pro")["lanes"][0];
    assert_eq!(own["label"], "gem", "{own:#}");
    let keys: Vec<&String> = own["pairs"].as_object().expect("pairs").keys().collect();
    assert_eq!(
        keys,
        ["Capabilities", "Changed in transit", "Model"],
        "a lane on its entry's own key names no account: {own:#}"
    );
}

/// Two models share an account cause and a route cause. Each cause draws
/// one line, before the first model one of its lanes is in, and keeps its
/// lane count over the raw lanes; fable, whose lanes carry both, sits under
/// them and its list item names both lanes; haiku, whose broken lane
/// shares the route cause, gathers under that line ahead of claude-mystery.
/// Fable's list item counts both lanes' states.
///
/// Mutation checks: let a model add only its first cause to its block
/// (`keys.slice(0, 1).forEach` in modelsCauseLayout) -> red (the route
/// cause's line moves down to haiku and fable sits under one line); give
/// every model its own block (never reuse `blockOf[keys[0]]`) -> red (haiku
/// no longer gathers under the line, it sorts after claude-mystery).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_a_model_under_two_causes_draws_both_lines_once() {
    let result = fleet(FLEET);

    let main: Vec<String> = drawn(&result)
        .iter()
        .filter(|r| r["kind"] == "cause" || r["section"] == "used")
        .map(|r| {
            if r["kind"] == "cause" {
                format!("cause {}", r["count"].as_str().expect("a count"))
            } else {
                r["upstream"].as_str().expect("an upstream").to_owned()
            }
        })
        .collect();
    assert_eq!(
        main,
        [
            "cause 1 lane",
            "cause 2 lanes",
            "claude-fable-5-2",
            "claude-haiku-5-5",
            "claude-mystery",
            "claude-next",
            "claude-opus-5-5",
            "gpt-5.6-sol",
        ],
        "{result:#}"
    );
    let ids: Vec<&str> = drawn(&result)
        .iter()
        .filter(|r| r["kind"] == "cause")
        .map(|r| r["id"].as_str().expect("an id"))
        .collect();
    assert_eq!(
        ids,
        [
            format!("models-cause-{}", id_key("account_unusable:anthropic#b")),
            format!("models-cause-{}", id_key("route_circuit_open:pt")),
        ],
        "{result:#}"
    );
    let fable = model_row(&result, "claude-fable-5-2");
    let lines = strs(&fable["state_lines"]);
    assert!(lines.contains(&"1 credential unusable"), "{fable:#}");
    assert!(lines.contains(&"1 circuit open"), "{fable:#}");
}

/// The picked opus model keeps its pane node and its focused button across
/// two refreshes, a re-order (one of its seats served as
/// credential_unusable, so it moves up by severity, past claude-next), and
/// a view switch and back; the pane's own scroll survives the refreshes.
/// After the switch the pane is still opus's and the button the same; a
/// pick of another model scrolls the pane to its top.
///
/// Mutation check: drop `pane.scrollTop = 0` from onListPick -> red (the
/// pane keeps its scroll on a pick).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_an_open_model_stays_open_as_a_lane_changes_state() {
    let result = populated(
        "models-survive",
        &[
            "window.routectlModels = { fleet: true, survivor: 'claude-opus-5-5' };",
            MODELS_DRIVER,
        ],
    );

    assert_eq!(result["picked"], "claude-opus-5-5", "{result:#}");
    assert_eq!(result["pane_scrollable"], true, "premise: {result:#}");
    let set = result["pane_scroll_set"].as_f64().expect("a scroll");
    assert!(set > 0.0, "premise: the pane scrolled: {result:#}");
    let rounds = result["refreshes"]["rounds"].as_array().expect("rounds");
    let obs: Vec<&Value> = std::iter::once(&result["refreshes"]["baseline"])
        .chain(rounds)
        .chain([&result["reordered"], &result["after_switch"]])
        .collect();
    assert_eq!(obs.len(), 5, "{result:#}");
    for (i, o) in obs.iter().enumerate() {
        assert_eq!(o["same_pane"], true, "pane replaced at {i}: {o:#}");
        assert_eq!(o["same_button"], true, "button replaced at {i}: {o:#}");
        assert_eq!(o["pane_upstream"], "claude-opus-5-5", "{o:#}");
        assert_eq!(o["current"], json!(["claude-opus-5-5"]), "{o:#}");
    }
    for o in &obs[..4] {
        assert_eq!(o["button_focused"], true, "focus lost: {o:#}");
        assert_eq!(o["pane_scroll"].as_f64(), Some(set), "{o:#}");
    }
    let order = |o: &Value| -> usize {
        o["order"]
            .as_array()
            .expect("order")
            .iter()
            .position(|u| u == "claude-opus-5-5")
            .expect("opus listed")
    };
    assert_eq!(order(obs[0]), 4, "{result:#}");
    assert_eq!(obs[0]["state"], "OK", "{result:#}");
    assert_eq!(order(&result["reordered"]), 3, "moved up: {result:#}");
    assert_eq!(
        result["reordered"]["state"], "1 credential unusableanthropic-b",
        "{result:#}"
    );
    assert_eq!(result["after_switch_refocus"], true, "{result:#}");
    assert!(
        result["scroll_before_pick"].as_f64() > Some(0.0),
        "{result:#}"
    );
    assert_eq!(result["after_pick"]["pane_scroll"], 0.0, "{result:#}");
}

/// Every id drawn in each model's pane is unique, and each lane panel's id
/// is built from its model's id and its lane key. A model served two lanes
/// on one key, or a lane whose changed count passes its checked count,
/// draws the section's error card in place of the list.
///
/// Mutation checks: drop the lane checkRowKeys call in modelsPane -> red
/// (the duplicate lane draws); drop the `changed > checked` test in
/// modelsCheckRow -> red (the bad count draws).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_row_and_lane_keys_stay_unique() {
    let result = fleet(FLEET);

    for pane in result["panes"].as_array().expect("panes") {
        let ids = strs(&pane["ids"]);
        let unique: std::collections::BTreeSet<&str> = ids.iter().copied().collect();
        assert_eq!(unique.len(), ids.len(), "{ids:?}");
    }
    let fable_id = format!("models-lanes-{}", id_key("claude-fable-5-2"));
    for lane in pane_of(&result, "claude-fable-5-2")["lanes"]
        .as_array()
        .expect("lanes")
    {
        let entry = lane["label"].as_str().expect("a label");
        assert_eq!(
            lane["id"],
            format!(
                "{fable_id}-lane-{}",
                id_key(&format!("{entry}#claude-fable-5-2"))
            ),
            "{lane:#}"
        );
    }

    for (case, opts) in [
        (
            "a duplicate lane",
            "window.routectlModels = { fleet: true, fleetDupLane: true };",
        ),
        (
            "changed past checked",
            "window.routectlModels = { fleet: true, fleetBadTransit: true };",
        ),
    ] {
        let snippets: &'static [&'static str] =
            Box::leak(vec![opts, MODELS_DRIVER].into_boxed_slice());
        let out = populated("models-fault", snippets);
        assert_eq!(out["error_cards"], 1, "{case}: {out:#}");
        assert_eq!(out["lists"], 0, "{case}: {out:#}");
    }
    let control = populated("models-fault", &[FLEET, MODELS_DRIVER]);
    assert_eq!(control["error_cards"], 0, "positive control: {control:#}");
    assert_eq!(control["lists"], 1, "positive control: {control:#}");
}

/// A six-lane model, two breakers retrying beside three logged-out seats and
/// one ok seat, each lane listed by an active attention item of its own: the
/// list item's state is one count per state, worst first (`3 credential
/// unusable`, then `2 retrying`), naming no lane, and each of the five lanes
/// is named by its own cause line, one lane each, without picking the
/// model. Positive control: the retrying lanes come first by lane
/// key and their token sorts first by name, so only the rank puts the
/// logged-out seats first.
///
/// Mutation checks: drop the rank comparison in modelsStateCounts -> red
/// (`2 retrying` first); count every lane once per state as one (`1`
/// instead of `entry.rows.length`) -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_a_mixed_model_counts_its_states_and_cause_lines_name_its_lanes() {
    let result = fleet("window.routectlModels = { fleet: true, fleetMixed: true };");

    let mixed = model_row(&result, "claude-mixed");
    assert_eq!(mixed["lane_count"], "6 lanes", "{mixed:#}");
    assert_eq!(
        strs(&mixed["state_lines"]),
        ["3 credential unusable", "2 retrying"],
        "{mixed:#}"
    );
    assert_eq!(
        mixed["state"], "3 credential unusable2 retrying",
        "{mixed:#}"
    );
    let subjects: Vec<&str> = drawn(&result)
        .iter()
        .filter(|r| r["kind"] == "cause" && r["count"] == "1 lane")
        .filter_map(|r| r["subject"].as_str())
        .filter(|s| s.starts_with("mixed-"))
        .collect();
    let mut sorted = subjects.clone();
    sorted.sort_unstable();
    assert_eq!(
        sorted,
        ["mixed-a", "mixed-b", "mixed-c", "mixed-d", "mixed-e"],
        "each lane not ok named by a cause line: {result:#}"
    );
}

// ---- the list beside one pane: picking, keys and survival ------------------

/// The picked item, the one tab stop and the pane's model, all the same.
fn assert_shows(o: &Value, upstream: &str, at: &str) {
    assert_eq!(o["pane_upstream"], upstream, "{at}: {o:#}");
    assert_eq!(o["current"], json!([upstream]), "{at}: {o:#}");
    assert_eq!(o["tab_stops"], json!([upstream]), "{at}: {o:#}");
}

/// On load the first item is picked: its button alone carries aria-current
/// and is the list's one tab stop, and its model fills the pane. Up, Down,
/// Home and End move focus along the list (End to the last item, Home to
/// the first) and leave the pick, the tab stop and the pane alone. Enter
/// picks the focused item, and so does Space, each once. Two refreshes
/// after that write nothing to the announcement region, move no focus and
/// set no fade.
///
/// Keys are dispatched as script events, which trigger no default click, so
/// the Enter and Space picks read here are the page's own.
///
/// Mutation checks: pick on focus (`items[next].click()` after the focus in
/// onListKey) -> red (the pane follows the arrows); make every button a tab
/// stop (`btn.tabIndex = 0`) -> red; drop the Enter and Space branch of
/// onListKey -> red (neither key picks); add the fade class in
/// listPaneDetail -> red (a refresh fades the pane).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_the_list_is_one_tab_stop_and_keys_move_focus_only() {
    let out = populated("models-keys", &[FLEET, MODELS_DRIVER]);

    let first = out["first_item"].as_str().expect("the first item");
    assert!(out["items"].as_u64() >= Some(6), "{out:#}");
    assert_shows(&out["load"], first, "load");
    assert_eq!(out["load"]["announce"], "", "{out:#}");
    let moves = out["moves"].as_array().expect("moves");
    let focused: Vec<&str> = moves
        .iter()
        .map(|m| m["focused"].as_str().expect("focus"))
        .collect();
    let ids: Vec<String> = [
        "claude-haiku-5-5",
        "claude-mystery",
        "claude-haiku-5-5",
        "gemini-3-pro",
        "claude-fable-5-2",
        "claude-haiku-5-5",
    ]
    .iter()
    .map(|u| model_id(u))
    .collect();
    assert_eq!(focused, ids, "{out:#}");
    for m in moves {
        assert_eq!(m["held"], true, "the page took the key: {m:#}");
        assert_shows(m, first, m["key"].as_str().unwrap_or(""));
        assert_eq!(m["announce_writes"], 0, "{m:#}");
    }

    assert_eq!(out["enter_target"], "claude-haiku-5-5", "{out:#}");
    assert_shows(&out["after_enter"], "claude-haiku-5-5", "Enter");
    assert_eq!(out["after_enter"]["announce_writes"], 1, "{out:#}");
    let space = out["space_target"].as_str().expect("the Space target");
    assert_shows(&out["after_space"], space, "Space");
    assert_eq!(out["after_space"]["announce_writes"], 2, "{out:#}");

    let refresh = &out["refresh"];
    let rounds = refresh["rounds"].as_array().expect("rounds");
    assert_eq!(rounds.len(), 2, "{out:#}");
    for o in std::iter::once(&refresh["baseline"]).chain(rounds) {
        assert_shows(o, space, "refresh");
        assert_eq!(o["announce_writes"], 2, "a refresh wrote: {o:#}");
        assert_eq!(o["focused"], out["after_space"]["focused"], "{o:#}");
    }
    for o in rounds {
        assert_eq!(o["fading"], false, "a refresh faded the pane: {o:#}");
    }
}

/// One pick at a wide window writes `Details for <id>` to the
/// announcement region once, and fades the pane in from the top: the lp
/// fade, for the fade token's 200 ms. A refresh before it set no fade.
/// Under reduced motion the pick sets no animation and the pane shows the
/// new model at once at full opacity.
///
/// Mutation check: drop the `.lp-fade` rule from the reduced-motion block
/// -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_a_pick_announces_once_and_fades_unless_motion_is_reduced() {
    let out = populated("models-motion", &[FLEET, MODELS_DRIVER]);
    let reduced = populated_with(
        "models-motion",
        &[FLEET, MODELS_DRIVER],
        &[WIDE, REDUCED_MOTION],
    );

    let target = out["target"].as_str().expect("a target");
    assert_eq!(out["refresh"]["fading"], false, "{out:#}");
    assert_eq!(out["refresh"]["announce_writes"], 0, "{out:#}");
    let pick = &out["at_once"];
    assert_shows(pick, target, "pick");
    assert_eq!(pick["announce"], format!("Details for {target}"), "{out:#}");
    assert_eq!(pick["announce_writes"], 1, "{out:#}");
    assert_eq!(pick["fading"], true, "{out:#}");
    assert_eq!(pick["animation"], "lp-fade", "{out:#}");
    assert_eq!(pick["animation_ms"].as_f64(), Some(200.0), "{out:#}");

    let quiet = &reduced["at_once"];
    assert_shows(quiet, target, "reduced");
    assert_eq!(quiet["animation"], "none", "{reduced:#}");
    assert_eq!(quiet["pane_opacity"], "1", "{reduced:#}");
}

/// When the picked model leaves the answers, the pane shows the first
/// model with no announcement, no fade, no focus move and no scroll, and
/// the pick is kept: when the model comes back, its pane comes back.
///
/// Mutation check: store the first key as the pick when the picked item is
/// gone (a setPicked call in listPaneShown) -> red (the pane stays on the
/// first model when the picked one returns).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_a_gone_pick_shows_the_first_model_and_returns_with_it() {
    let out = populated("models-fallback", &[FLEET, MODELS_DRIVER]);

    let picked = out["picked"].as_str().expect("the pick");
    let first = out["first"].as_str().expect("the first item");
    assert_ne!(picked, first, "premise: {out:#}");
    let before = &out["before"];
    assert_eq!(before["pane_upstream"], picked, "{out:#}");
    for at in ["gone", "gone_again"] {
        let o = &out[at];
        assert_shows(o, first, at);
        assert_eq!(
            o["announce_writes"], before["announce_writes"],
            "{at}: {o:#}"
        );
        assert_eq!(o["fading"], false, "{at}: {o:#}");
        assert_eq!(o["focused"], before["focused"], "{at}: {o:#}");
        assert_eq!(o["scroll_y"], before["scroll_y"], "{at}: {o:#}");
    }
    assert_shows(&out["back"], picked, "back");
    assert_eq!(
        out["back"]["announce_writes"], before["announce_writes"],
        "{out:#}"
    );
}

/// A setup the list and pane are laid out in, and whether they stack there.
const LAYOUT_SETUPS: [(&str, &str, u32, bool); 4] = [
    ("720 px", "--window-size=720,900", 16, true),
    ("1024 px", "--window-size=1024,900", 16, false),
    ("1440 px", "--window-size=1440,900", 16, false),
    ("1440 px, 200% text", "--window-size=1440,900", 32, true),
];

/// The list and the pane sit side by side at 1024 and 1440 px, the pane
/// held under the top bar while the page scrolls (its top at `--topbar-h`,
/// the bar's own bottom edge); they stack at 720 px and at 1440 px with 200%
/// text, the pane under the list, and nothing scrolls sideways. A pick at a
/// wide window announces and leaves focus on the button; a pick where they
/// stack scrolls the pane to the top of the view, under the bar, focuses its
/// heading and writes nothing to the announcement region.
///
/// Mutation checks: narrow the 56em query in dash_list_pane.css to 10em ->
/// red (720 px stays side by side); set `.lp-detail` `top: 0` -> red (the
/// pane slides under the bar); never take the stacked branch in onListPick
/// -> red (no focus on the heading, and an announcement).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_list_and_pane_sit_side_by_side_or_stack() {
    for (at, window, font_px, stacks) in LAYOUT_SETUPS {
        let preferences = json!({ "webkit": { "webprefs": { "default_font_size": font_px } } });
        let out = browser::run_scenario_in_profile(
            &browser::Scenario {
                name: "models-layout",
                hash: "models",
                snippets: &[FLEET, MODELS_DRIVER],
                budget_ms: MODELS_BUDGET_MS,
            },
            &[window],
            &preferences,
        )
        .result;

        assert_eq!(
            out["root_font_px"].as_f64(),
            Some(f64::from(font_px)),
            "{at}: {out:#}"
        );
        assert_eq!(out["page_scrolls_sideways"], false, "{at}: {out:#}");
        let (list, pane) = (&out["list"], &out["pane"]);
        let target = out["target"].as_str().expect("a target");
        let after = &out["after_pick"];
        assert_shows(after, target, at);
        let bar = out["topbar_h"].as_f64().expect("--topbar-h");
        assert!(
            (bar - out["topbar_bottom"].as_f64().expect("the bar")).abs() < 1.0,
            "{at}: --topbar-h is the bar's height: {out:#}"
        );
        if stacks {
            assert!(
                edge(pane, "top") >= edge(list, "bottom") - 1.0,
                "{at}: the pane is under the list: {out:#}"
            );
            assert_eq!(out["pane_position"], "static", "{at}: {out:#}");
            assert_eq!(
                after["focused"], "models-lanes-detail-title",
                "{at}: {out:#}"
            );
            assert_eq!(after["announce_writes"], 0, "{at}: {out:#}");
            let top = out["pane_top_after_pick"].as_f64().expect("the pane top");
            assert!(
                (top - bar).abs() < 2.0,
                "{at}: the stacked pane scrolled under the bar: {out:#}"
            );
        } else {
            assert!(
                edge(pane, "left") >= edge(list, "right") - 1.0,
                "{at}: side by side: {out:#}"
            );
            assert!(
                (edge(pane, "top") - edge(list, "top")).abs() < 2.0,
                "{at}: tops level: {out:#}"
            );
            assert_eq!(out["pane_position"], "sticky", "{at}: {out:#}");
            assert!(
                out["sticky_range"].as_f64() > Some(40.0),
                "{at}: premise: the list runs past the pane: {out:#}"
            );
            assert!(
                edge(&out["scrolled_list"], "top") < bar - 20.0,
                "{at}: premise: the list scrolled under the bar: {out:#}"
            );
            let scrolled = edge(&out["scrolled_pane"], "top");
            assert!(
                (scrolled - bar).abs() < 1.0,
                "{at}: the pane top {scrolled} is not --topbar-h {bar}: {out:#}"
            );
            assert_eq!(
                after["focused"],
                model_id(target),
                "{at}: focus stays on the button: {out:#}"
            );
            assert_eq!(after["announce"], format!("Details for {target}"), "{at}");
            assert_eq!(after["announce_writes"], 1, "{at}: {out:#}");
            assert_eq!(
                after["scroll_y"], out["before_pick"]["scroll_y"],
                "{at}: {out:#}"
            );
        }
    }
}

// ---- the pane: one thing per row ------------------------------------------

/// On the dense case, every model picked in turn, the pane joins no two
/// values with `, ` in any text node, draws no chip, and every row holds one
/// name cell and one value cell with at most one element in it. Every lane
/// accounts for its seven capabilities, each seen one a row and the rest
/// one counted line, and no lane draws a `Refuses` group; a refused
/// capability is its own row, marked `Refused`. The dense seats carry every
/// grade of learned evidence on well-known keys: the third seat's
/// unconfirmed and advisory suspicions read `Suspected (1 observation)` and
/// `Possibly ignored`, each followed by its own `Does not affect routing`
/// note, and its probe-confirmed refusal reads `Refused`; the second
/// seat's suspicion under the operator's override reads the override's
/// words with no note. The three refusals a request can look up each add their
/// own `May use fallback when requested`, and no other note is drawn. Positive
/// control:
/// a planted lane with a comma-joined row, one joined with no space, a row
/// extending `Stored, not in use` into a comma list and a row of two value
/// elements is reported four times, and its rows that are exactly `Stored,
/// not in use` or the grouped figure `1,234,567 tokens` are not.
///
/// Mutation checks: draw a lane's refusals as one row of comma-joined
/// capability names in modelsLaneRows -> red (a comma); drop the note
/// in modelsLaneRows -> red (no note); count only commas followed by a
/// space in joiningCommas -> red (the no-space row goes unreported).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_pane_has_no_comma_list_or_chip_row() {
    let out = case_named(UiCase::Dense, "models-one-per-row", &[MODELS_DRIVER]);

    let control = strs(&out["control"]);
    assert_eq!(
        control,
        [
            "comma: web search, thinking",
            "comma: search,thinking",
            "comma: Stored, not in use, thinking",
            "values: worksrefused",
        ],
        "positive control: {out:#}"
    );
    let panes = out["panes"].as_array().expect("panes");
    assert!(panes.len() >= 10, "every dense model picked: {out:#}");
    let mut saw_refusal = false;
    let mut notes: Vec<&str> = Vec::new();
    let mut seat_caps = std::collections::BTreeMap::new();
    for pane in panes {
        assert_eq!(pane["faults"], json!([]), "{pane:#}");
        notes.extend(strs(&pane["notes"]));
        assert!(pane["rows"].as_u64() >= Some(4), "{pane:#}");
        for lane in pane["lanes"].as_array().expect("lanes") {
            let caps = strs(&lane["groups"]["Capabilities"]);
            let seen = caps
                .iter()
                .filter(|c| !c.ends_with(" not yet seen"))
                .count();
            let unseen: usize = caps
                .iter()
                .filter_map(|c| c.strip_suffix(" not yet seen"))
                .map(|n| n.parse::<usize>().expect("a count"))
                .sum();
            assert_eq!(seen + unseen, 7, "seven capabilities: {lane:#}");
            assert!(lane["groups"]["Refuses"].is_null(), "{lane:#}");
            saw_refusal |= caps.iter().any(|c| c.ends_with(" Refused"));
            if let Some(label) = lane["label"].as_str().filter(|l| l.starts_with("seat-")) {
                seat_caps.insert(label.to_owned(), caps.clone());
            }
        }
    }
    assert!(saw_refusal, "positive control: a refused row: {out:#}");
    assert_eq!(
        notes,
        [
            MAY_MOVE_NOTE,
            MAY_MOVE_NOTE,
            ROUTING_NOTE,
            MAY_MOVE_NOTE,
            ROUTING_NOTE
        ],
        "one note under each refused or suspected row: {out:#}"
    );
    for (seat, row) in [
        ("seat-3", "Web search Suspected (1 observation)"),
        ("seat-3", "Extended thinking Possibly ignored"),
        ("seat-3", "Structured output Refused"),
        ("seat-2", "Computer use Unsupported by config"),
    ] {
        assert!(
            seat_caps.get(seat).is_some_and(|caps| caps.contains(&row)),
            "{seat}: `{row}`: {seat_caps:#?}"
        );
    }
}

/// A lane with two nicknames draws one link per row: the first row named
/// `Model`, the second with an empty name cell in the same column, each
/// link the only element of its value cell.
///
/// Mutation check: append every later link to the `Model` row's value cell
/// in modelsLaneRows -> red (one row holds two links).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_each_nickname_is_its_own_row() {
    let out = populated(
        "models-one-per-row",
        &[
            "window.routectlModels = { fleet: true, fleetTwoNames: true };",
            MODELS_DRIVER,
        ],
    );

    let opus = out["panes"]
        .as_array()
        .expect("panes")
        .iter()
        .find(|p| p["upstream"] == "claude-opus-5-5")
        .expect("the opus pane");
    assert_eq!(opus["faults"], json!([]), "{opus:#}");
    let pt = opus["lanes"]
        .as_array()
        .expect("lanes")
        .iter()
        .find(|l| l["label"] == "pt")
        .expect("the pt lane");
    assert_eq!(strs(&pt["names"]), ["pt-opus", "pt-opus-fast"], "{pt:#}");
    let order = strs(&pt["order"]);
    let at = order
        .iter()
        .position(|n| *n == "Model")
        .expect("a Model row");
    assert_eq!(order[at + 1], "", "the second nickname's row: {pt:#}");
}

// ---- the list through a refresh and a held key --------------------------------

/// A refresh that drops the focused item puts focus back on the picked
/// item's button, and one that drops the picked item (while it holds focus)
/// puts it on the first item, now shown in the pane; focus never falls to
/// the page body. With focus outside the list (a tab), or on nothing, a
/// refresh that drops an item leaves it there. Positive control: the
/// dropped items are gone from the list.
///
/// Mutation checks: drop the listPaneHoldFocus call in listPane -> red
/// (focus on `body`); drop its `list.contains(active)` test -> red (with
/// nothing focused, the refresh focuses the picked item).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_a_refresh_that_drops_the_focused_item_keeps_focus_in_the_list() {
    let out = populated("models-focus-drop", &[FLEET, MODELS_DRIVER]);

    let item = |key: &str| format!("item {}", out[key].as_str().expect("a model"));
    assert_eq!(out["before"], item("focused"), "{out:#}");
    assert_eq!(out["after_focused_gone"], item("picked"), "{out:#}");
    assert_eq!(out["after_picked_gone"], item("first"), "{out:#}");
    assert_eq!(out["pane_after_picked_gone"], out["first"], "{out:#}");
    assert_eq!(out["outside_before"], "id tab-traffic", "{out:#}");
    assert_eq!(out["outside_after"], "id tab-traffic", "{out:#}");
    assert_eq!(out["third_listed"], false, "positive control: {out:#}");
    assert_eq!(out["nothing_before"], "body", "{out:#}");
    assert_eq!(out["nothing_after"], "body", "{out:#}");
    assert_eq!(out["fourth_listed"], false, "positive control: {out:#}");
}

/// A held Enter or Space picks once: the first key down picks, and every
/// auto-repeated key down after it is held back from the page (no scroll)
/// without picking again, as is Space's key up, so the announcement is
/// written once. Positive control: a single Enter press picks once and
/// writes once.
///
/// Mutation check: click on every key down (drop `!e.repeat` in onListKey)
/// -> red (four picks).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_a_held_enter_or_space_picks_and_announces_once() {
    let out = populated("models-held-key", &[FLEET, MODELS_DRIVER]);

    for (case, press, held) in [
        ("one Enter", &out["once"], json!([true, false])),
        (
            "held Enter",
            &out["enter"],
            json!([true, true, true, true, false]),
        ),
        (
            "held Space",
            &out["space"],
            json!([true, true, true, true, true]),
        ),
    ] {
        assert_eq!(press["picks"], 1, "{case}: {press:#}");
        assert_eq!(press["writes"], 1, "{case}: {press:#}");
        assert_eq!(press["pane"], press["target"], "{case}: {press:#}");
        assert_eq!(
            press["announce"],
            format!("Details for {}", press["target"].as_str().expect("a model")),
            "{case}: {press:#}"
        );
        assert_eq!(press["scrolled"], false, "{case}: {press:#}");
        assert_eq!(
            press["held"], held,
            "{case}: key downs, then key up: {press:#}"
        );
    }
}

// ---- evidence words --------------------------------------------------------

/// The populated fixture's compat lane and its model.
const GLM_LANE: &str = "compat#glm-5";
const GLM_MODEL: &str = "glm-5";

/// The populated fixture's API-key sonnet lane, where the fixture config
/// forces `structured_output` on and `computer_use` off.
const SONNET_LANE: &str = "anthropic#claude-sonnet-4-5";
const SONNET_MODEL: &str = "claude-sonnet-4-5";

/// The populated fixture's Bedrock model, the kind the shipped beta seed
/// applies to.
const BED_MODEL: &str = "anthropic.claude-test-v1:0";

const ROUTING_NOTE: &str = "Does not affect routing";

/// The evidence words checked at these sizes.
const EVIDENCE_SETUPS: [(&str, &str); 2] = [
    ("720 px", "--window-size=720,987"),
    ("1440 px", "--window-size=1440,987"),
];

fn bed_lane() -> String {
    format!("bed#{BED_MODEL}")
}

/// The learned grades a negative can carry, by how the registry entry reads.
#[derive(Clone, Copy)]
enum Grade {
    /// Seen once on an inferred signal: waiting for corroboration.
    Pending,
    /// A corroborated live F3 negative: shown, routes nothing.
    Advisory,
    /// A corroborated negative a probe confirmed.
    ProbeConfirmed,
    /// An explicit rejection.
    Explicit,
}

fn learned_negative(
    lane: &str,
    key: &str,
    grade: Grade,
    now: std::time::Instant,
) -> routectl_router::LearnedRegistryEntry {
    use routectl_core::capability::{EvidenceSource, FailurePhase, SignalTier, Verdict};
    let (phase, tier, observations, source) = match grade {
        Grade::Pending => (
            FailurePhase::F1,
            SignalTier::Inferred,
            1,
            EvidenceSource::Live,
        ),
        Grade::Advisory => (
            FailurePhase::F3,
            SignalTier::Inferred,
            2,
            EvidenceSource::Live,
        ),
        Grade::ProbeConfirmed => (
            FailurePhase::F3,
            SignalTier::Inferred,
            2,
            EvidenceSource::Probe,
        ),
        Grade::Explicit => (
            FailurePhase::F1,
            SignalTier::SelfIdentifying,
            3,
            EvidenceSource::Live,
        ),
    };
    routectl_router::LearnedRegistryEntry {
        signal_tier: tier,
        observations,
        source,
        phase,
        ..learned_entry(lane, key.to_owned(), Verdict::LearnedBroken(phase), now)
    }
}

fn learned_positive(
    lane: &str,
    key: &str,
    now: std::time::Instant,
) -> routectl_router::LearnedRegistryEntry {
    learned_entry(
        lane,
        key.to_owned(),
        routectl_core::capability::Verdict::VerifiedWorking,
        now,
    )
}

use crate::handlers::status::models::fixture::learned_entry;

/// The models panel's rows over the populated fixture's config and targets
/// (its Bedrock model given its learned lane, so it has a row), with
/// `entries` resident and the shipped beta seed in force, built through
/// the lane-cell resolver and the panel's own projection.
fn built_rows(entries: &[routectl_router::LearnedRegistryEntry], now: std::time::Instant) -> Value {
    built_rows_over(
        crate::handlers::status::panel_fixtures::fixture_config(),
        entries,
        now,
    )
}

/// [`built_rows`] over `config` in place of the fixture's own.
fn built_rows_over(
    config: routectl_router::Config,
    entries: &[routectl_router::LearnedRegistryEntry],
    now: std::time::Instant,
) -> Value {
    built_panel_over(config, entries, now)["rows"].clone()
}

/// The whole models panel [`built_rows_over`] takes its rows from.
fn built_panel_over(
    config: routectl_router::Config,
    entries: &[routectl_router::LearnedRegistryEntry],
    now: std::time::Instant,
) -> Value {
    use crate::handlers::status::models::{ModelInputs, models_panel};
    use crate::handlers::status::panel_fixtures::fixture_targets;
    use crate::lane_cell::{CellSources, LearnedSnapshot, lane_metas, resolve_lanes};
    let overrides = routectl_router::OverrideRegistry::build(&config);
    let seed = routectl_router::shipped_beta_seed_scope();
    let refusal_answers = routectl_router::LearnedRefusalAnswers::at_start(&config, entries, now);
    let sources = CellSources {
        config: &config,
        overrides: &overrides,
        learned: LearnedSnapshot {
            entries,
            now: Some((now, FIXTURE_NOW_MS)),
            refusal_answers: &refusal_answers,
            seed_clears: &[],
        },
        beta_seed: seed,
    };
    let metas = lane_metas(&config, entries);
    let columns = crate::commands::doctor::capability_columns(seed, &metas, entries, &overrides);
    let targets = fixture_targets()
        .into_iter()
        .map(|target| {
            if target.upstream == BED_MODEL {
                routectl_router::router::RouteTargetStatus {
                    learned_lane: routectl_router::StateKey::parse(&bed_lane()),
                    ..target
                }
            } else {
                target
            }
        })
        .collect();
    let panel = models_panel(ModelInputs {
        now_ms: FIXTURE_NOW_MS,
        targets,
        credentials: std::collections::BTreeMap::new(),
        lanes: resolve_lanes(&metas, &columns, &sources),
        transit: routectl_router::wire_check_state::WireCheckState::default().transit_snapshot(),
        learning_enabled: config.capability.enabled,
    });
    serde_json::to_value(panel).expect("the models panel serializes")
}

/// The driver input serving `rounds` of built rows, the swap scenarios
/// picking `model`.
fn built_input(rounds: &[Value], model: &str) -> &'static str {
    Box::leak(
        format!(
            "window.routectlModels = {{ builtRounds: {}, evidenceModel: {} }};",
            Value::from(rounds.to_vec()),
            Value::from(model)
        )
        .into_boxed_str(),
    )
}

fn evidence_run(name: &'static str, input: &'static str, window: &str) -> Value {
    populated_with(
        name,
        Box::leak(vec![input, MODELS_DRIVER].into_boxed_slice()),
        &[window],
    )
}

/// The rows of the lane labelled `label` in a view the evidence scenarios
/// read.
fn lane_rows<'a>(view: &'a Value, label: &str) -> &'a Vec<Value> {
    view["lanes"]
        .as_array()
        .expect("lanes")
        .iter()
        .find(|l| l["label"] == label)
        .unwrap_or_else(|| panic!("no `{label}` lane: {view:#}"))["rows"]
        .as_array()
        .expect("rows")
}

/// The capability row named `name` among `rows`, and the row after it.
fn cap_and_next<'a>(rows: &'a [Value], name: &str) -> (&'a Value, Option<&'a Value>) {
    let at = rows
        .iter()
        .position(|r| r["kind"] == "cap" && r["name"] == name)
        .unwrap_or_else(|| panic!("no `{name}` row: {rows:#?}"));
    (&rows[at], rows.get(at + 1))
}

fn is_note(row: Option<&Value>) -> bool {
    row.is_some_and(|r| r["kind"] == "note")
}

/// What a capability row should show: its words, whether it is marked
/// unsupported, its tooltip's head, a part its tooltip carries, and whether
/// a routing note follows it.
struct Shown<'a> {
    words: &'a str,
    unsupported: bool,
    title_head: String,
    title_part: &'a str,
    noted: bool,
}

fn assert_cap(rows: &[Value], name: &str, want: &Shown, at: &str) {
    let (cap, next) = cap_and_next(rows, name);
    assert_eq!(cap["value"], want.words, "{at}: `{name}`: {cap:#}");
    assert_eq!(
        cap["unsupported"], want.unsupported,
        "{at}: `{name}` mark: {cap:#}"
    );
    let title = cap["title"].as_str().expect("a tooltip");
    assert!(
        title.starts_with(&want.title_head) && title.contains(want.title_part),
        "{at}: `{name}` tooltip `{title}`"
    );
    assert_eq!(is_note(next), want.noted, "{at}: `{name}` note: {rows:#?}");
    if let Some(note) = next.filter(|_| want.noted) {
        assert_eq!(note["value"], ROUTING_NOTE, "{at}: {note:#}");
        assert_note_under(cap, note, at);
    }
}

/// `note` is drawn as a note of `cap`: read right after its value, starting at
/// the value's edge, under it and inside the same row.
fn assert_note_under(cap: &Value, note: &Value, at: &str) {
    assert_eq!(
        note["follows_value"], true,
        "{at}: name, value, then note: {note:#}"
    );
    assert!(
        (px(note, "value_box", "left") - px(cap, "value_box", "left")).abs() < 0.5,
        "{at}: the note starts at its row's value edge: {cap:#} {note:#}"
    );
    assert!(
        px(note, "value_box", "top") >= px(cap, "value_box", "bottom") - 0.5,
        "{at}: the note sits under its value: {cap:#} {note:#}"
    );
}

/// Every row of `view` keeps its value inside its own row, past its name,
/// and inside the window; nothing scrolls sideways.
fn assert_rows_fit(view: &Value, at: &str) {
    assert_eq!(view["page_scrolls_sideways"], false, "{at}: {view:#}");
    assert_eq!(view["pane_scrolls_sideways"], false, "{at}: {view:#}");
    let width = view["inner_width"].as_f64().expect("the window width");
    for lane in view["lanes"].as_array().expect("lanes") {
        for row in lane["rows"].as_array().expect("rows") {
            if row["kind"] == "other" {
                continue;
            }
            assert!(
                px(row, "value_box", "top") >= px(row, "row_box", "top") - 0.5
                    && px(row, "value_box", "bottom") <= px(row, "row_box", "bottom") + 0.5,
                "{at}: a value outside its row: {row:#}"
            );
            assert!(
                px(row, "value_box", "left") >= px(row, "name_box", "right"),
                "{at}: a value inside its name: {row:#}"
            );
            assert!(
                px(row, "value_box", "right") <= width + 0.5,
                "{at}: a value past the window: {row:#}"
            );
        }
    }
}

fn pane_view<'a>(out: &'a Value, upstream: &str) -> &'a Value {
    out["panes"]
        .as_array()
        .expect("panes")
        .iter()
        .find(|p| p["pane_upstream"] == upstream)
        .unwrap_or_else(|| panic!("no `{upstream}` pane: {out:#}"))
}

/// A learned capability row reads how strong its evidence is, at 720 and
/// 1440 px, on rows the real builders made: an unconfirmed suspicion reads
/// `Suspected (1 observation)` and a corroborated advisory one `Possibly
/// ignored`, each with the note `Does not affect routing` under its value,
/// neither marked unsupported; a probe-confirmed and an explicit refusal read `Refused`,
/// marked, with no note; a confirmed positive reads `Verified`. Each
/// tooltip still starts with the raw key and verdict token and carries the
/// evidence token. An override over a learned negative reads the
/// override's words with no note, and the shipped seed's withhold reads
/// `Withheld by default`, never `Refused`. Every value sits inside its own
/// row and nothing scrolls sideways. Positive control: two notes are drawn.
///
/// Mutation checks: map `advisory` to `Refused` in MODELS_EVIDENCE_WORDS ->
/// red (the advisory row); drop the note in modelsLaneRows -> red
/// (no note); drop `&& !modelsIsSuspicion(cell)` in modelsCapabilityRow ->
/// red (a suspicion is marked); drop the seed arm of modelsCellWords -> red
/// (the seed row reads `Refused`).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_capability_rows_read_their_evidence_words() {
    let now = std::time::Instant::now();
    let entries = [
        learned_negative(GLM_LANE, "web_search", Grade::Pending, now),
        learned_negative(GLM_LANE, "computer_use", Grade::Advisory, now),
        learned_negative(GLM_LANE, "prompt_caching", Grade::ProbeConfirmed, now),
        learned_negative(GLM_LANE, "thinking", Grade::Explicit, now),
        learned_positive(GLM_LANE, "forced_tool_choice", now),
        learned_negative(SONNET_LANE, "structured_output", Grade::Explicit, now),
        learned_negative(SONNET_LANE, "computer_use", Grade::Pending, now),
    ];
    let input = built_input(&[built_rows(&entries, now)], GLM_MODEL);
    let seeded = routectl_router::shipped_beta_seed_scope().seeded_keys();
    assert!(!seeded.is_empty(), "premise: the shipped seed names a flag");

    for (at, window) in EVIDENCE_SETUPS {
        let out = evidence_run("models-evidence", input, window);

        let glm = pane_view(&out, GLM_MODEL);
        assert_rows_fit(glm, at);
        let rows = lane_rows(glm, "compat");
        let head = |key: &str, token: &str| format!("{key} - {token}");
        for (name, want) in [
            (
                "Web search",
                Shown {
                    words: "Suspected (1 observation)",
                    unsupported: false,
                    title_head: head("web_search", "broken"),
                    title_part: ", evidence pending",
                    noted: true,
                },
            ),
            (
                "Computer use",
                Shown {
                    words: "Possibly ignored",
                    unsupported: false,
                    title_head: head("computer_use", "broken"),
                    title_part: ", evidence advisory",
                    noted: true,
                },
            ),
            (
                "Prompt caching",
                Shown {
                    words: "Refused",
                    unsupported: true,
                    title_head: head("prompt_caching", "broken"),
                    title_part: ", evidence authoritative",
                    noted: false,
                },
            ),
            (
                "Extended thinking",
                Shown {
                    words: "Refused",
                    unsupported: true,
                    title_head: head("thinking", "broken"),
                    title_part: ", evidence authoritative",
                    noted: false,
                },
            ),
            (
                "Forced tool choice",
                Shown {
                    words: "Verified",
                    unsupported: false,
                    title_head: head("forced_tool_choice", "verified"),
                    title_part: ", evidence verified",
                    noted: false,
                },
            ),
        ] {
            assert_cap(rows, name, &want, at);
        }
        let notes = rows.iter().filter(|r| r["kind"] == "note").count();
        assert_eq!(notes, 2, "{at}: positive control: {rows:#?}");

        let sonnet = pane_view(&out, SONNET_MODEL);
        assert_rows_fit(sonnet, at);
        let rows = lane_rows(sonnet, "anthropic");
        for (name, want) in [
            (
                "Structured output",
                Shown {
                    words: "Supported by config",
                    unsupported: false,
                    title_head: head("structured_output", "forced_supported"),
                    title_part: ", decided by override",
                    noted: false,
                },
            ),
            (
                "Computer use",
                Shown {
                    words: "Unsupported by config",
                    unsupported: true,
                    title_head: head("computer_use", "forced_unsupported"),
                    title_part: ", decided by override",
                    noted: false,
                },
            ),
        ] {
            assert_cap(rows, name, &want, at);
        }

        let bed = pane_view(&out, BED_MODEL);
        assert_rows_fit(bed, at);
        let rows = lane_rows(bed, "bed");
        for key in &seeded {
            let want = Shown {
                words: "Withheld by default",
                unsupported: true,
                title_head: head(key, "broken"),
                title_part: ", decided by seed",
                noted: false,
            };
            assert_cap(rows, &routectl_router::capability_label(key), &want, at);
        }
    }
}

/// The shipped seed's withhold and an actual learned refusal of the same
/// flag on the same lane, served one after the other: the seed reads
/// `Withheld by default` (its token still `broken`, decided by seed, no
/// evidence) with no note, the learned refusal `Refused` with its evidence and
/// `Normally removed before sending`, both marked, and focus stays on the
/// picked item.
///
/// Mutation check: drop the seed arm of modelsCellWords -> red (the seed
/// round reads `Refused`).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_a_seed_withhold_reads_withheld_and_a_learned_refusal_reads_refused() {
    let now = std::time::Instant::now();
    let key = routectl_router::shipped_beta_seed_scope()
        .seeded_keys()
        .into_iter()
        .next()
        .expect("premise: the shipped seed names a flag");
    let refusal = learned_negative(&bed_lane(), &key, Grade::Explicit, now);
    let input = built_input(
        &[built_rows(&[], now), built_rows(&[refusal], now)],
        BED_MODEL,
    );

    let out = evidence_run("models-evidence-swap", input, WIDE);

    let views = out["views"].as_array().expect("views");
    assert_eq!(views.len(), 2, "{out:#}");
    let name = routectl_router::capability_label(&key);
    let seed = cap_and_next(lane_rows(&views[0], "bed"), &name).0;
    let learned = cap_and_next(lane_rows(&views[1], "bed"), &name).0;
    assert_eq!(
        [&seed["value"], &learned["value"]],
        ["Withheld by default", "Refused"],
        "{out:#}"
    );
    let seed_title = seed["title"].as_str().expect("a tooltip");
    assert!(
        seed_title.starts_with(&format!("{key} - broken")),
        "{seed_title}"
    );
    assert!(seed_title.contains(", decided by seed"), "{seed_title}");
    assert!(!seed_title.contains(", evidence "), "{seed_title}");
    let learned_title = learned["title"].as_str().expect("a tooltip");
    assert!(
        learned_title.starts_with(&format!("{key} - broken")),
        "{learned_title}"
    );
    assert!(
        learned_title.contains(", decided by learned"),
        "{learned_title}"
    );
    assert!(
        learned_title.contains(", evidence authoritative"),
        "{learned_title}"
    );
    for view in views {
        assert_eq!(view["focused"], format!("item {BED_MODEL}"), "{view:#}");
        assert_eq!(view["pane_upstream"], BED_MODEL, "{view:#}");
    }
    let none: &[&str] = &[];
    assert_eq!(notes_under(lane_rows(&views[0], "bed"), &name), none);
    assert_eq!(
        notes_under(lane_rows(&views[1], "bed"), &name),
        [REMOVED_NOTE]
    );
}

/// A poll that moves a picked model's learned cell from advisory to
/// verified, back to advisory, then to authoritative, all built by the real
/// builders: the words, the note (a suspicion's, then the refusal's own)
/// and the mark follow each round, and focus stays on the picked item
/// throughout.
///
/// Mutation check: map `advisory` to `Refused` in MODELS_EVIDENCE_WORDS ->
/// red (the advisory rounds).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_a_poll_swaps_evidence_words_and_keeps_focus() {
    let now = std::time::Instant::now();
    let advisory = built_rows(
        &[learned_negative(
            SONNET_LANE,
            "web_search",
            Grade::Advisory,
            now,
        )],
        now,
    );
    let verified = built_rows(&[learned_positive(SONNET_LANE, "web_search", now)], now);
    let refused = built_rows(
        &[learned_negative(
            SONNET_LANE,
            "web_search",
            Grade::Explicit,
            now,
        )],
        now,
    );
    let input = built_input(
        &[advisory.clone(), verified, advisory, refused],
        SONNET_MODEL,
    );

    let out = evidence_run("models-evidence-swap", input, WIDE);

    let views = out["views"].as_array().expect("views");
    assert_eq!(views.len(), 4, "{out:#}");
    let want = [
        ("Possibly ignored", false, Some(ROUTING_NOTE)),
        ("Verified", false, None),
        ("Possibly ignored", false, Some(ROUTING_NOTE)),
        ("Refused", true, Some(MAY_MOVE_NOTE)),
    ];
    for (i, (view, (words, unsupported, note))) in views.iter().zip(want).enumerate() {
        let at = format!("round {i}");
        assert_eq!(
            view["focused"],
            format!("item {SONNET_MODEL}"),
            "{at}: {view:#}"
        );
        assert_eq!(view["pane_upstream"], SONNET_MODEL, "{at}: {view:#}");
        let rows = lane_rows(view, "anthropic");
        let (cap, _) = cap_and_next(rows, "Web search");
        assert_eq!(cap["value"], words, "{at}: {cap:#}");
        assert_eq!(cap["unsupported"], unsupported, "{at}: {cap:#}");
        let want: Vec<&str> = note.into_iter().collect();
        assert_eq!(notes_under(rows, "Web search"), want, "{at}: {rows:#?}");
        let notes = rows.iter().filter(|r| r["kind"] == "note").count();
        assert_eq!(notes, want.len(), "{at}: one note at most: {rows:#?}");
    }
}

/// A learned cell whose evidence token this page has no words for, or
/// which carries none, reads its verdict words, marked when unsupported,
/// with no routing note; a suspicion's grade on a cell another tier decides
/// draws no note either.
///
/// Mutation check: read `MODELS_EVIDENCE_WORDS[cell.evidence]` without the
/// known-token test in modelsEvidence -> red (the unknown grade reads
/// `undefined`).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_an_unknown_or_absent_evidence_reads_the_verdict_words() {
    let out = evidence_run(
        "models-evidence",
        "window.routectlModels = { extraCapabilities: [\
         { capability: 'graded_oddly', verdict: 'broken', supported: false, layer: 'learned', \
           evidence: 'tentative', action: 'strip' },\
         { capability: 'graded_null', verdict: 'broken', supported: false, layer: 'learned', \
           evidence: null, action: 'strip' },\
         { capability: 'ungraded', verdict: 'verified', supported: true, layer: 'learned', \
           action: 'allow' },\
         { capability: 'overridden', verdict: 'forced_supported', supported: true, \
           layer: 'override', evidence: 'pending', action: 'allow' }] };",
        WIDE,
    );

    let glm = pane_view(&out, GLM_MODEL);
    let rows = lane_rows(glm, "compat");
    for (name, words, unsupported) in [
        ("graded oddly", "Refused", true),
        ("graded null", "Refused", true),
        ("ungraded", "Works", false),
        ("overridden", "Supported by config", false),
    ] {
        let (cap, next) = cap_and_next(rows, name);
        assert_eq!(cap["value"], words, "`{name}`: {cap:#}");
        assert_eq!(cap["unsupported"], unsupported, "`{name}`: {cap:#}");
        assert!(!is_note(next), "`{name}`: no note: {rows:#?}");
    }
    let (oddly, _) = cap_and_next(rows, "graded oddly");
    assert!(
        oddly["title"].as_str().is_some_and(
            |t| t.starts_with("graded_oddly - broken") && t.contains(", evidence tentative")
        ),
        "{oddly:#}"
    );
}

// ---- what a refusal does ---------------------------------------------------

const REMOVED_NOTE: &str = "Normally removed before sending";
const CHANGED_NOTE: &str = "Normally changed before sending";
const MAY_MOVE_NOTE: &str = "May use fallback when requested";
const DUE_NOTE: &str = "Due for a re-test";

/// The learned refusals of every effect: on the glm chat lane a dropped
/// temperature and a replayed artifact; on the sonnet API-key lane a refused web
/// search, a stripped tool type, an effort level written as another and a
/// withheld beta flag; and a dropped field due for a re-test. The chat lane also
/// holds the web search and the tool type, neither of which it is ever sent.
fn refusals_of_every_effect(now: std::time::Instant) -> Vec<routectl_router::LearnedRegistryEntry> {
    let field = crate::handlers::status::health::fixture::field_key;
    let refusal = |lane, key: String, value| learned_value(lane, key, value, Grade::Explicit, now);
    vec![
        refusal(GLM_LANE, field("temperature"), None),
        refusal(GLM_LANE, "web_search".into(), None),
        refusal(GLM_LANE, "advisor".into(), None),
        refusal(GLM_LANE, "reasoning_replay:codex".into(), None),
        refusal(SONNET_LANE, "web_search".into(), None),
        refusal(SONNET_LANE, "advisor".into(), None),
        refusal(
            SONNET_LANE,
            field("output_config.effort.xhigh"),
            Some(routectl_router::VerdictValue::Shape("high")),
        ),
        refusal(SONNET_LANE, unseeded_flag_key(), None),
        routectl_router::LearnedRegistryEntry {
            expires_at: now
                .checked_sub(std::time::Duration::from_secs(1))
                .expect("a lapsed expiry"),
            ..refusal(SONNET_LANE, field("temperature"), None)
        },
    ]
}

/// The key of a beta flag no shipped seed names.
fn unseeded_flag_key() -> String {
    routectl_router::beta_capability_key("some-flag-2026-01-01").expect("a well-formed flag")
}

/// Each learned `Refused` row says what happens to a request in one note
/// of ordinary text under it, on rows the real builders made, at 720 and
/// 1440 px: a dropped setting, a stripped tool and a withheld flag `Normally
/// removed before sending`, a value written as another `Normally changed
/// before sending`, and a refused web search `May use fallback when
/// requested`. A refusal whose window has ended reads `Due for a re-test`
/// instead. The rows with nothing certain to say read `Refused` with no
/// note: a tool the lane is never sent, a replayed artifact, and cells whose
/// effect is absent, null or a value this page does not know, or whose action
/// is `none` or `mixed`; a known effect on a row that is no confirmed refusal
/// draws none either. No row or note is a tab stop, and each tooltip keeps its
/// raw tokens.
///
/// Mutation checks: swap two texts in MODELS_REFUSAL_NOTES -> red; draw a note
/// by `cell.action` in modelsRefusalNote -> red (the replay row and the cells
/// with no known effect); drop its own-property test -> red (the `toString`
/// cell); drop its authoritative test -> red (the graded-oddly cell).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_a_refused_row_says_what_happens_to_a_request() {
    let now = std::time::Instant::now();
    let rows = built_rows(&refusals_of_every_effect(now), now);
    let cell = |name: &str, action: &str, evidence: &str, effect: Option<Value>| {
        let mut cell = json!({
            "capability": name, "verdict": "broken", "supported": false,
            "layer": "learned", "evidence": evidence, "action": action
        });
        if let Some(effect) = effect {
            cell["refusal_effect"] = effect;
        }
        cell
    };
    let sure = "authoritative";
    let extra = json!([
        cell("effect_absent", "adjust", sure, None),
        cell("effect_null", "adjust", sure, Some(Value::Null)),
        cell("effect_unknown", "adjust", sure, Some(json!("reworded"))),
        cell("effect_builtin", "adjust", sure, Some(json!("toString"))),
        cell("effect_moved_absent", "route_away", sure, None),
        cell("action_none", "none", sure, Some(Value::Null)),
        cell("action_mixed", "mixed", sure, Some(Value::Null)),
        cell(
            "graded_oddly",
            "adjust",
            "tentative",
            Some(json!("removed"))
        ),
    ]);
    let input = learning_input(
        &[json!({ "rows": rows, "learning_enabled": true })],
        GLM_MODEL,
        Some(&extra),
    );
    let field = crate::handlers::status::health::fixture::field_key;
    let label = routectl_router::capability_label;

    for (at, window) in EVIDENCE_SETUPS {
        let out = evidence_run("models-evidence", input, window);

        let glm = pane_view(&out, GLM_MODEL);
        let sonnet = pane_view(&out, SONNET_MODEL);
        let (chat, api) = (lane_rows(glm, "compat"), lane_rows(sonnet, "anthropic"));
        for (rows, key, action, note) in [
            (chat, field("temperature"), "adjust", Some(REMOVED_NOTE)),
            (chat, "web_search".into(), "route_away", None),
            (chat, "advisor".into(), "strip", None),
            (chat, "reasoning_replay:codex".into(), "route_away", None),
            (api, "web_search".into(), "route_away", Some(MAY_MOVE_NOTE)),
            (api, "advisor".into(), "strip", Some(REMOVED_NOTE)),
            (
                api,
                field("output_config.effort.xhigh"),
                "adjust",
                Some(CHANGED_NOTE),
            ),
            (api, unseeded_flag_key(), "withhold", Some(REMOVED_NOTE)),
            (api, field("temperature"), "reprobe", Some(DUE_NOTE)),
        ] {
            let name = label(&key);
            let (cap, next) = cap_and_next(rows, &name);
            let want: Vec<&str> = note.into_iter().collect();
            assert_eq!(cap["value"], "Refused", "{at} `{key}`: {cap:#}");
            assert_eq!(notes_under(rows, &name), want, "{at} `{key}`: {rows:#?}");
            let title = cap["title"].as_str().expect("a tooltip");
            assert!(
                title.starts_with(&format!("{key} - broken, {action}")),
                "{at} `{key}`: {title}"
            );
            assert_eq!(cap["tab_index"], -1, "{at} `{key}`: no tab stop");
            if let Some(note_row) = next.filter(|_| note.is_some()) {
                assert_note_under(cap, note_row, at);
                assert_eq!(note_row["tab_index"], -1, "{at} `{key}`: no tab stop");
                assert_eq!(note_row["title"], "", "{at} `{key}`: visible text only");
            }
        }
        for name in [
            "effect absent",
            "effect null",
            "effect unknown",
            "effect builtin",
            "effect moved absent",
            "action none",
            "action mixed",
            "graded oddly",
        ] {
            assert_eq!(
                cap_and_next(chat, name).0["value"],
                "Refused",
                "{at} {name}"
            );
            assert_eq!(
                notes_under(chat, name),
                Vec::<&str>::new(),
                "{at} `{name}`: {chat:#?}"
            );
        }
        for view in [glm, sonnet] {
            assert_rows_fit(view, at);
            assert_eq!(view["faults"], json!([]), "{at}: {view:#}");
        }
    }
}

/// Polls that change what a refusal does while the pane stays open, on rows
/// the real builders made: the temperature row says it is removed, then that
/// fallback may serve (the entry now points at this machine, where nothing is
/// repaired before sending), then only `Stored, not in use` with learning off,
/// then removed again. The web search beside it, which this chat lane is never
/// sent, has a note only in the round with learning off. The value stays
/// `Refused` and focus stays on the picked item.
///
/// Mutation check: read modelsRefusalNote ahead of the learning-off test in
/// modelsCapNote, with the effect served -> red (the learning-off round).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_a_refusals_note_follows_each_poll() {
    let now = std::time::Instant::now();
    let entries = refusals_of_every_effect(now);
    let on = built_panel_over(config_learning(true), &entries, now);
    let mut local = config_learning(true);
    local
        .providers
        .get_mut("compat")
        .expect("the fixture's chat entry")
        .base_url = Some("http://127.0.0.1:9/v1".to_string());
    let moved = built_panel_over(local, &entries, now);
    // The effect a just-read panel held, served beside the switch turned off:
    // the page must not repeat it.
    let mut off = on.clone();
    off["learning_enabled"] = json!(false);
    let input = learning_input(&[on.clone(), moved, off, on], GLM_MODEL, None);

    let out = evidence_run("models-evidence-swap", input, WIDE);

    let views = out["views"].as_array().expect("views");
    let rounds: [(&[&str], &[&str]); 4] = [
        (&[REMOVED_NOTE], &[]),
        (&[MAY_MOVE_NOTE], &[]),
        (&[STORED_NOTE], &[STORED_NOTE]),
        (&[REMOVED_NOTE], &[]),
    ];
    assert_eq!(views.len(), rounds.len(), "{out:#}");
    for (i, (view, (temperature, search))) in views.iter().zip(rounds).enumerate() {
        let at = format!("round {i}");
        let rows = lane_rows(view, "compat");
        for (name, want) in [("Temperature", temperature), ("Web search", search)] {
            assert_eq!(
                cap_and_next(rows, name).0["value"],
                "Refused",
                "{at} {name}"
            );
            assert_eq!(notes_under(rows, name), want, "{at} {name}: {rows:#?}");
        }
        assert_eq!(view["focused"], format!("item {GLM_MODEL}"), "{at}");
        assert_eq!(view["faults"], json!([]), "{at}: {view:#}");
    }
}

/// A refused capability whose name wraps at every size checked, longer than a
/// beta flag's may be.
fn cell_with_a_wrapping_name() -> Value {
    let name = ["a-refused-setting-with-a-long-name"; 5].join("_");
    json!([{
        "capability": name,
        "verdict": "broken", "supported": false, "layer": "learned",
        "evidence": "authoritative", "action": "withhold", "refusal_effect": "removed"
    }])
}

/// The sizes the page fully supports, with the default text size of each.
const NOTE_SETUPS: [(&str, &str, u32); 4] = [
    ("720 px", "--window-size=720,987", 16),
    ("1024 px", "--window-size=1024,987", 16),
    ("1440 px", "--window-size=1440,987", 16),
    ("1440 px, 200% text", "--window-size=1440,987", 32),
];

/// Every note sits directly under its own value and well clear of the row after
/// it, however many lines the name takes, at each supported size: a limit's, a
/// suspicion's, a default withhold's and a refusal's, then with learning off the
/// stored ones. The space above a note is that of a one-line name, and at most a
/// third of the space below. A note is read, and copied, after the name and the
/// value, a space between each two.
///
/// Mutation checks: drop `grid-template-rows` from `.models-row--noted` -> red
/// (the wrapped name); drop its `padding-bottom` -> red (the space below); append
/// the note without its space in modelsAddNote -> red (the row's text).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_every_note_is_nearest_its_own_value() {
    let now = std::time::Instant::now();
    let lane = bed_lane();
    let seeded = routectl_router::shipped_beta_seed_scope().seeded_keys();
    let entries = [
        learned_negative(&lane, &unseeded_flag_key(), Grade::Explicit, now),
        learned_negative(&lane, &seeded[0], Grade::Pending, now),
        learned_negative(&lane, "web_search", Grade::Explicit, now),
        learned_negative(&lane, "computer_use", Grade::Pending, now),
        learned_ceiling(&lane, 8_192, Grade::Explicit, now),
    ];
    let on = built_panel_over(config_learning(true), &entries, now);
    let off = built_panel_over(config_learning(false), &entries, now);
    let wrapping = cell_with_a_wrapping_name();
    let input = learning_input(&[on, off], BED_MODEL, Some(&wrapping));
    let rounds: [&[&str]; 2] = [
        &[
            REMOVED_NOTE,
            DEFAULT_SUSPICION_NOTE,
            MAY_MOVE_NOTE,
            ROUTING_NOTE,
            "Higher limits are normally lowered to 8,192",
        ],
        &[STORED_NOTE, "Learned suspicion not in use"],
    ];

    for (at, window, font_px) in NOTE_SETUPS {
        let preferences = json!({ "webkit": { "webprefs": { "default_font_size": font_px } } });
        let out = browser::run_scenario_in_profile(
            &browser::Scenario {
                name: "models-evidence-swap",
                hash: "models",
                snippets: Box::leak(vec![input, MODELS_DRIVER].into_boxed_slice()),
                budget_ms: MODELS_BUDGET_MS,
            },
            &[window],
            &preferences,
        )
        .result;

        let views = out["views"].as_array().expect("views");
        assert_eq!(views.len(), rounds.len(), "{at}: {out:#}");
        for (view, want) in views.iter().zip(rounds) {
            assert_rows_fit(view, at);
            assert_eq!(view["faults"], json!([]), "{at}: {view:#}");
            let rows = lane_rows(view, "bed");
            for text in want {
                assert!(
                    rows.iter()
                        .any(|r| r["kind"] == "note" && r["value"] == *text),
                    "{at}: positive control: `{text}`: {rows:#?}"
                );
            }
            assert_notes_nearest_their_value(rows, at);
            let copied = view["lanes"]
                .as_array()
                .expect("lanes")
                .iter()
                .find(|l| l["label"] == "bed")
                .expect("the lane")["copied"]
                .as_str()
                .expect("the copied text")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            for pair in rows.windows(2).filter(|p| p[1]["kind"] == "note") {
                let said = ["name", "value"].map(|k| pair[0][k].as_str().expect("a cell"));
                let line = format!(
                    "{} {}",
                    said.join(" "),
                    pair[1]["value"].as_str().expect("a note")
                );
                assert_eq!(pair[1]["row_text"], line, "{at}");
                assert!(copied.contains(&line), "{at}: `{line}` in `{copied}`");
            }
        }
    }
}

/// The space over every note is the same and at most a third of the space under
/// it; at least one of the names beside them wraps and at least one does not.
fn assert_notes_nearest_their_value(rows: &[Value], at: &str) {
    let mut above = Vec::new();
    let mut lines = Vec::new();
    for (i, note) in rows.iter().enumerate().filter(|(_, r)| r["kind"] == "note") {
        let cap = &rows[i - 1];
        let next = &rows[i + 1];
        let next_top = ["name_text", "value_text"]
            .iter()
            .filter(|cell| !next[**cell].is_null())
            .map(|cell| px(next, cell, "top"))
            .fold(f64::MAX, f64::min);
        let over = px(note, "value_text", "top") - px(cap, "value_text", "bottom");
        let under = next_top - px(note, "value_text", "bottom");
        assert!(
            under >= 3.0 * over.max(1.0),
            "{at}: {over} px over the note, {under} px under it: {cap:#} {note:#}"
        );
        above.push(over);
        lines.push(
            (px(cap, "name_text", "bottom") - px(cap, "name_text", "top"))
                / px(cap, "name_text", "line"),
        );
    }
    assert!(
        lines.iter().any(|n| *n > 1.5) && lines.iter().any(|n| *n < 1.5),
        "{at}: positive control: a wrapped name and one on one line: {lines:?}"
    );
    assert!(spread(&above) < 1.0, "{at}: the space over each: {above:?}");
}

// ---- output limits and capability labels ----------------------------------

/// The learned output limit's capability key.
fn max_tokens_key() -> String {
    crate::handlers::status::health::fixture::field_key("max_tokens")
}

/// A learned refusal on `lane`'s `key` applying `value`.
fn learned_value(
    lane: &str,
    key: String,
    value: Option<routectl_router::VerdictValue>,
    grade: Grade,
    now: std::time::Instant,
) -> routectl_router::LearnedRegistryEntry {
    routectl_router::LearnedRegistryEntry {
        value,
        ..learned_negative(lane, &key, grade, now)
    }
}

fn learned_ceiling(
    lane: &str,
    tokens: u32,
    grade: Grade,
    now: std::time::Instant,
) -> routectl_router::LearnedRegistryEntry {
    learned_value(
        lane,
        max_tokens_key(),
        Some(routectl_router::VerdictValue::Ceiling(tokens)),
        grade,
        now,
    )
}

const SEAT_LANE: &str = "claude-seat#claude-sonnet-4-5";

/// How the note of a limit that is applied before sending starts.
const LOWERED: &str = "Higher limits";

/// The `(ceiling, ceiling_usable, action)` the built rows serve for `lane`'s
/// output limit cell.
fn served_limit(rows: &Value, lane: &str) -> Value {
    let key = max_tokens_key();
    let cell = rows
        .as_array()
        .expect("rows")
        .iter()
        .find(|r| r["lane"] == lane)
        .unwrap_or_else(|| panic!("no {lane} row"))["capabilities"]
        .as_array()
        .expect("capabilities")
        .iter()
        .find(|c| c["capability"] == key.as_str())
        .unwrap_or_else(|| panic!("no {lane} limit cell"))
        .clone();
    json!([cell["ceiling"], cell["ceiling_usable"], cell["action"]])
}

/// The `Output limit` row of `rows`, and the notes under its value.
fn limit_and_notes<'a>(rows: &'a [Value], at: &str) -> (&'a Value, Vec<&'a Value>) {
    let found: Vec<usize> = rows
        .iter()
        .enumerate()
        .filter(|(_, r)| r["kind"] == "cap" && r["name"] == "Output limit")
        .map(|(i, _)| i)
        .collect();
    assert_eq!(found.len(), 1, "{at}: one limit row: {rows:#?}");
    let notes = rows[found[0] + 1..]
        .iter()
        .take_while(|r| r["kind"] == "note")
        .collect();
    (&rows[found[0]], notes)
}

/// The field namespace prefix, assembled at run time: one router module owns
/// the literal.
fn field_prefix() -> String {
    ["field", ""].join(":")
}

/// A learned output limit with routing authority reads as the limit, on rows
/// the real builders made, at 720 and 1440 px: named `Output limit`, a usable
/// 8192 reads `8,192 tokens` with the one note `Higher limits are normally
/// lowered to 8,192`, the exact floor on a lane routectl does not repair before
/// sending (its address is on this machine) reads `4,096 tokens` with `May use
/// fallback above 4,096`, and a value routing ignores (4095) reads `Unusable limit`
/// with `May use fallback when a request sets a limit`, no figure of it
/// anywhere on the pane. None is marked as a capability the lane cannot use.
/// A pending ceiling reads the suspicion words and `Does not affect routing`,
/// not a limit; a learned temperature refusal on the lane routectl does not
/// repair reads `Temperature` and `Refused` with the refusal's note, never a
/// limit's. Each tooltip still starts with the raw key; no visible text
/// carries the field prefix; one value per row and nothing scrolls sideways.
///
/// Mutation checks: show the figure for an unusable limit in
/// modelsLimitWords -> red (the 4095 row); drop the authoritative test in
/// modelsLimitOf -> red (the pending row reads `8,192 tokens`); draw the
/// fallback note for `adjust` in modelsLimitNote -> red (the 8192 row).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_output_limits_read_their_tokens_and_notes() {
    let now = std::time::Instant::now();
    let entries = [
        learned_ceiling(SONNET_LANE, 8_192, Grade::Explicit, now),
        learned_ceiling(SEAT_LANE, 4_095, Grade::Explicit, now),
        learned_ceiling(GLM_LANE, 4_096, Grade::Explicit, now),
        learned_ceiling(&bed_lane(), 8_192, Grade::Pending, now),
        learned_value(
            GLM_LANE,
            crate::handlers::status::health::fixture::field_key("temperature"),
            None,
            Grade::Explicit,
            now,
        ),
    ];
    let mut config = crate::handlers::status::panel_fixtures::fixture_config();
    config
        .providers
        .get_mut("compat")
        .expect("the fixture's chat entry")
        .base_url = Some("http://127.0.0.1:9/v1".to_string());
    let rows = built_rows_over(config, &entries, now);
    assert_eq!(
        [
            served_limit(&rows, SONNET_LANE),
            served_limit(&rows, GLM_LANE),
            served_limit(&rows, SEAT_LANE),
        ],
        [
            json!([8_192, true, "adjust"]),
            json!([4_096, true, "route_away"]),
            json!([4_095, false, "route_away"]),
        ],
        "premise: the served limits"
    );
    let input = built_input(&[rows], GLM_MODEL);
    let key = max_tokens_key();

    for (at, window) in EVIDENCE_SETUPS {
        let out = evidence_run("models-evidence", input, window);

        let sonnet = pane_view(&out, SONNET_MODEL);
        let glm = pane_view(&out, GLM_MODEL);
        let bed = pane_view(&out, BED_MODEL);
        for (lane, view, words, note) in [
            (
                "anthropic",
                sonnet,
                "8,192 tokens",
                "Higher limits are normally lowered to 8,192",
            ),
            (
                "compat",
                glm,
                "4,096 tokens",
                "May use fallback above 4,096",
            ),
            (
                "claude-seat",
                sonnet,
                "Unusable limit",
                "May use fallback when a request sets a limit",
            ),
        ] {
            let at = format!("{at} {lane}");
            let (cap, notes) = limit_and_notes(lane_rows(view, lane), &at);
            assert_eq!(cap["value"], words, "{at}: {cap:#}");
            assert_eq!(cap["unsupported"], false, "{at}: {cap:#}");
            let title = cap["title"].as_str().expect("a tooltip");
            assert!(
                title.starts_with(&format!("{key} - broken")),
                "{at}: {title}"
            );
            assert_eq!(notes.len(), 1, "{at}: one note: {notes:#?}");
            assert_eq!(notes[0]["value"], note, "{at}: {notes:#?}");
            assert_note_under(cap, notes[0], &at);
        }
        let sonnet_text = sonnet["text"].as_str().expect("the pane text");
        assert!(
            !sonnet_text.contains("4,095") && !sonnet_text.contains("4095"),
            "{at}: an unusable value is no figure: {sonnet_text}"
        );
        assert!(
            sonnet_text.contains("8,192"),
            "{at}: positive control: {sonnet_text}"
        );

        let (pending, notes) = limit_and_notes(lane_rows(bed, "bed"), at);
        assert_eq!(
            pending["value"], "Suspected (1 observation)",
            "{at}: {pending:#}"
        );
        assert_eq!(notes.len(), 1, "{at}: {notes:#?}");
        assert_eq!(notes[0]["value"], ROUTING_NOTE, "{at}: {notes:#?}");

        let glm_rows = lane_rows(glm, "compat");
        let (drop, _) = cap_and_next(glm_rows, "Temperature");
        assert_eq!(drop["value"], "Refused", "{at}: {drop:#}");
        assert_eq!(
            notes_under(glm_rows, "Temperature"),
            [MAY_MOVE_NOTE],
            "{at}: {drop:#}"
        );

        for view in [sonnet, glm, bed] {
            assert_rows_fit(view, at);
            assert_eq!(view["faults"], json!([]), "{at}: {view:#}");
            let text = view["text"].as_str().expect("the pane text");
            assert!(
                !text.contains(&field_prefix()),
                "{at}: a raw key shown: {text}"
            );
        }
    }
}

/// A learned limit whose entry has lapsed is served `reprobe`: a usable and an
/// unusable limit alike say only that they are due for a re-test, on rows the
/// real builders made, at 720 and 1440 px.
/// The usable one reads `8,192 tokens` and the unusable one `Unusable limit`,
/// and each tooltip still names `reprobe`. Positive control: in the same
/// panel a usable limit served `adjust` and an unusable one served
/// `route_away` each draw their note.
///
/// Mutation check: drop the `MODELS_DUE` test in modelsCapNote -> red (the
/// lapsed rows lose their note).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_a_lapsed_limit_says_only_that_it_is_due() {
    let now = std::time::Instant::now();
    let lapsed = |lane: &str, tokens: u32| routectl_router::LearnedRegistryEntry {
        expires_at: now
            .checked_sub(std::time::Duration::from_secs(1))
            .expect("a lapsed expiry"),
        ..learned_ceiling(lane, tokens, Grade::Explicit, now)
    };
    let entries = [
        learned_ceiling(SONNET_LANE, 8_192, Grade::Explicit, now),
        learned_ceiling(SEAT_LANE, 4_095, Grade::Explicit, now),
        lapsed(GLM_LANE, 8_192),
        lapsed(&bed_lane(), 4_095),
    ];
    let rows = built_rows(&entries, now);
    assert_eq!(
        [
            served_limit(&rows, SONNET_LANE),
            served_limit(&rows, SEAT_LANE),
            served_limit(&rows, GLM_LANE),
            served_limit(&rows, &bed_lane()),
        ],
        [
            json!([8_192, true, "adjust"]),
            json!([4_095, false, "route_away"]),
            json!([8_192, true, "reprobe"]),
            json!([4_095, false, "reprobe"]),
        ],
        "premise: the served limits"
    );
    let input = built_input(&[rows], GLM_MODEL);

    for (at, window) in EVIDENCE_SETUPS {
        let out = evidence_run("models-evidence", input, window);

        let sonnet = pane_view(&out, SONNET_MODEL);
        let glm = pane_view(&out, GLM_MODEL);
        let bed = pane_view(&out, BED_MODEL);
        for (lane, view, words, note) in [
            (
                "anthropic",
                sonnet,
                "8,192 tokens",
                Some("Higher limits are normally lowered to 8,192"),
            ),
            (
                "claude-seat",
                sonnet,
                "Unusable limit",
                Some("May use fallback when a request sets a limit"),
            ),
            ("compat", glm, "8,192 tokens", Some(DUE_NOTE)),
            ("bed", bed, "Unusable limit", Some(DUE_NOTE)),
        ] {
            let at = format!("{at} {lane}");
            let (cap, notes) = limit_and_notes(lane_rows(view, lane), &at);
            assert_eq!(cap["value"], words, "{at}: {cap:#}");
            let title = cap["title"].as_str().expect("a tooltip");
            let action = match lane {
                "anthropic" => "adjust",
                "claude-seat" => "route_away",
                _ => "reprobe",
            };
            assert!(
                title.contains(&format!(", {action}")),
                "{at}: the action stays in the tooltip: {title}"
            );
            let drawn: Vec<Value> = notes.iter().map(|n| n["value"].clone()).collect();
            let want: Vec<Value> = note.map(Value::from).into_iter().collect();
            assert_eq!(drawn, want, "{at}: {notes:#?}");
        }
        for view in [glm, bed] {
            let text = view["text"].as_str().expect("the pane text");
            assert!(
                !text.contains("fallback") && !text.contains(LOWERED),
                "{at}: {text}"
            );
            assert_rows_fit(view, at);
            assert_eq!(view["faults"], json!([]), "{at}: {view:#}");
        }
    }
}

/// With learning off, the served action on a learned limit is `none`: a
/// usable limit still reads `8,192 tokens` and an unusable one `Unusable
/// limit`, and neither draws a note.
///
/// Mutation check: drop the `route_away` test in modelsLimitNote -> red (both
/// rows gain a note).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_a_limit_with_no_action_draws_no_fallback_note() {
    let now = std::time::Instant::now();
    let mut config = crate::handlers::status::panel_fixtures::fixture_config();
    config.capability.enabled = false;
    let entries = [
        learned_ceiling(SONNET_LANE, 8_192, Grade::Explicit, now),
        learned_ceiling(SEAT_LANE, 4_095, Grade::Explicit, now),
    ];
    let rows = built_rows_over(config, &entries, now);
    assert_eq!(
        [
            served_limit(&rows, SONNET_LANE),
            served_limit(&rows, SEAT_LANE)
        ],
        [json!([8_192, true, "none"]), json!([4_095, false, "none"])],
        "premise: learning off serves no action"
    );
    let input = built_input(&[rows], SONNET_MODEL);

    let out = evidence_run("models-evidence", input, WIDE);

    let sonnet = pane_view(&out, SONNET_MODEL);
    for (lane, words) in [
        ("anthropic", "8,192 tokens"),
        ("claude-seat", "Unusable limit"),
    ] {
        let (cap, notes) = limit_and_notes(lane_rows(sonnet, lane), lane);
        assert_eq!(cap["value"], words, "{lane}: {cap:#}");
        assert!(notes.is_empty(), "{lane}: no fallback note: {notes:#?}");
    }
    let text = sonnet["text"].as_str().expect("the pane text");
    assert!(
        !text.contains("fallback") && !text.contains(LOWERED),
        "{text}"
    );
}

/// Every capability row the builders made is named by its cell's `label`
/// (an `Output limit`, a `Web search`), never by its key; a cell served
/// without a label reads its key with its underscores spaced. A labelled
/// name is plain text in a span; only the raw-key fallback is set as code.
/// No visible text carries the field prefix, and each tooltip starts with
/// the raw key.
///
/// Mutation checks: name the row by `cell.capability` in modelsCapName -> red
/// (every labelled row); set every name as code in modelsCapRow -> red (the
/// labelled rows).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_capability_rows_are_named_by_their_label() {
    let now = std::time::Instant::now();
    let entries = [
        learned_ceiling(GLM_LANE, 8_192, Grade::Explicit, now),
        learned_negative(GLM_LANE, "web_search", Grade::Explicit, now),
        learned_positive(GLM_LANE, "thinking", now),
    ];
    let rows = built_rows(&entries, now);
    let served: Vec<(String, String)> = rows
        .as_array()
        .expect("rows")
        .iter()
        .find(|r| r["lane"] == GLM_LANE)
        .expect("the glm row")["capabilities"]
        .as_array()
        .expect("capabilities")
        .iter()
        .filter(|c| c["verdict"] != "unknown")
        .map(|c| {
            (
                c["capability"].as_str().expect("a key").to_owned(),
                c["label"].as_str().expect("a label").to_owned(),
            )
        })
        .collect();
    assert!(
        served
            .iter()
            .any(|(key, label)| key.replace('_', " ") != *label),
        "positive control: a label differs from its spaced key: {served:?}"
    );
    let input: &'static str = Box::leak(
        format!(
            "window.routectlModels = {{ builtRounds: {}, extraCapabilities: [\
             {{ capability: 'unlabelled_cap', verdict: 'verified', supported: true, \
             layer: 'learned', action: 'allow' }}] }};",
            Value::from(vec![rows])
        )
        .into_boxed_str(),
    );

    let out = evidence_run("models-evidence", input, WIDE);

    let glm = pane_view(&out, GLM_MODEL);
    let drawn = lane_rows(glm, "compat");
    for (key, label) in &served {
        let (cap, _) = cap_and_next(drawn, label);
        let title = cap["title"].as_str().expect("a tooltip");
        assert!(
            title.starts_with(&format!("{key} - ")),
            "`{label}`: {title}"
        );
        assert_eq!(cap["name_tag"], "span", "`{label}`: {cap:#}");
    }
    let (fallback, _) = cap_and_next(drawn, "unlabelled cap");
    assert_eq!(fallback["name_tag"], "code", "{fallback:#}");
    assert!(
        fallback["title"]
            .as_str()
            .is_some_and(|t| t.starts_with("unlabelled_cap - verified")),
        "{fallback:#}"
    );
    let text = glm["text"].as_str().expect("the pane text");
    assert!(!text.contains(&field_prefix()), "a raw key shown: {text}");
}

// ---- learning off -----------------------------------------------------------

const STORED_NOTE: &str = "Stored, not in use";

/// The driver input serving each of `panels`' rows and its
/// `learning_enabled` (left out where the panel carries none) one round
/// after another, the swap scenarios picking `model`, with `extra` cells
/// added to every lane when given.
fn learning_input(panels: &[Value], model: &str, extra: Option<&Value>) -> &'static str {
    let rows: Vec<Value> = panels.iter().map(|p| p["rows"].clone()).collect();
    let flags: Vec<Value> = panels
        .iter()
        .map(|p| p.get("learning_enabled").cloned().unwrap_or(Value::Null))
        .collect();
    let extra = extra.map_or_else(String::new, |e| format!(", extraCapabilities: {e}"));
    Box::leak(
        format!(
            "window.routectlModels = {{ builtRounds: {}, learningRounds: {}, evidenceModel: {}{extra} }};",
            Value::from(rows),
            Value::from(flags),
            Value::from(model)
        )
        .into_boxed_str(),
    )
}

/// The fixture config with capability learning switched to `enabled`.
fn config_learning(enabled: bool) -> routectl_router::Config {
    let mut config = crate::handlers::status::panel_fixtures::fixture_config();
    config.capability.enabled = enabled;
    config
}

/// The notes of the capability row named `name`.
fn notes_under<'a>(rows: &'a [Value], name: &str) -> Vec<&'a str> {
    let at = rows
        .iter()
        .position(|r| r["kind"] == "cap" && r["name"] == name)
        .unwrap_or_else(|| panic!("no `{name}` row: {rows:#?}"));
    rows[at + 1..]
        .iter()
        .take_while(|r| r["kind"] == "note")
        .map(|r| r["value"].as_str().expect("a note value"))
        .collect()
}

/// The served layer token of `lane`'s `key` cell in `panel`.
fn served_layer<'a>(panel: &'a Value, lane: &str, key: &str) -> &'a Value {
    &panel["rows"]
        .as_array()
        .expect("rows")
        .iter()
        .find(|r| r["lane"] == lane)
        .unwrap_or_else(|| panic!("no {lane} row"))["capabilities"]
        .as_array()
        .expect("capabilities")
        .iter()
        .find(|c| c["capability"] == key)
        .unwrap_or_else(|| panic!("no {lane} {key} cell"))["layer"]
}

/// Learned entries of every kind the pane shows: on the glm lane a pending
/// and an advisory suspicion, an explicit refusal, a confirmed positive and
/// a usable output limit; a usable limit on the sonnet API-key lane (whose
/// config overrides `structured_output` and `computer_use`, each also
/// carrying a learned entry under the override) and an unusable one on the
/// seat lane.
fn learning_off_entries(now: std::time::Instant) -> Vec<routectl_router::LearnedRegistryEntry> {
    vec![
        learned_negative(GLM_LANE, "web_search", Grade::Pending, now),
        learned_negative(GLM_LANE, "computer_use", Grade::Advisory, now),
        learned_negative(GLM_LANE, "thinking", Grade::Explicit, now),
        learned_positive(GLM_LANE, "forced_tool_choice", now),
        learned_ceiling(GLM_LANE, 4_096, Grade::Explicit, now),
        learned_ceiling(SONNET_LANE, 8_192, Grade::Explicit, now),
        learned_negative(SONNET_LANE, "structured_output", Grade::Explicit, now),
        learned_negative(SONNET_LANE, "computer_use", Grade::Pending, now),
        learned_ceiling(SEAT_LANE, 4_095, Grade::Explicit, now),
    ]
}

/// A pin, a representability withhold and a cell whose nicknames disagree,
/// on their layer tokens (none for the mixed cell), each added to every
/// lane.
fn operator_and_mixed_cells() -> Value {
    use routectl_router::{ACTION_ALLOW, ACTION_MIXED, ACTION_WITHHOLD, Layer, VERDICT_MIXED};
    json!([
        {
            "capability": "pinned_flag", "verdict": "forced_supported", "supported": true,
            "layer": Layer::Pin.as_str(), "action": ACTION_ALLOW
        },
        {
            "capability": "unsendable_flag", "verdict": "unrepresentable", "supported": false,
            "layer": Layer::Representability.as_str(), "action": ACTION_WITHHOLD
        },
        {
            "capability": "split_flag", "verdict": VERDICT_MIXED, "supported": null,
            "layer": null, "action": ACTION_MIXED
        }
    ])
}

/// With learning off, at 720 and 1440 px, on rows the real builders made:
/// each learned row (`Suspected (1 observation)`, `Possibly ignored`,
/// `Refused`, `Verified`, a usable limit `4,096 tokens` and `8,192 tokens`
/// and an `Unusable limit`) keeps its value and is followed by exactly one
/// note, `Stored, not in use`, drawn under its value; no pane shows a
/// routing or fallback note. Rows another tier decides (the operator's
/// overrides over learned entries, the shipped seed's withhold, a pin, a
/// representability withhold) and a mixed cell carry no note. One value per
/// row, the stored note's comma reported as no fault, and nothing scrolls
/// sideways. Positive control: seven stored notes are drawn, one per learned
/// row.
///
/// Mutation checks: mark every cell with a layer in modelsCapNote (drop the
/// learned-layer test) -> red (the override and seed rows gain a note); draw
/// the routing or fallback note beside the stored one -> red (two notes, and
/// a fallback text on the pane).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_learning_off_marks_each_learned_row_stored_not_in_use() {
    use routectl_router::Layer;
    let now = std::time::Instant::now();
    let panel = built_panel_over(config_learning(false), &learning_off_entries(now), now);
    assert_eq!(
        panel["learning_enabled"], false,
        "premise: learning off served"
    );
    let seeded = routectl_router::shipped_beta_seed_scope().seeded_keys();
    assert!(!seeded.is_empty(), "premise: the shipped seed names a flag");
    let limit = max_tokens_key();
    for (lane, key, layer) in [
        (GLM_LANE, "web_search", Layer::Learned),
        (GLM_LANE, "computer_use", Layer::Learned),
        (GLM_LANE, "thinking", Layer::Learned),
        (GLM_LANE, "forced_tool_choice", Layer::Learned),
        (GLM_LANE, limit.as_str(), Layer::Learned),
        (SONNET_LANE, limit.as_str(), Layer::Learned),
        (SEAT_LANE, limit.as_str(), Layer::Learned),
        (SONNET_LANE, "structured_output", Layer::Override),
        (SONNET_LANE, "computer_use", Layer::Override),
        (bed_lane().as_str(), seeded[0].as_str(), Layer::Seed),
    ] {
        assert_eq!(
            served_layer(&panel, lane, key),
            layer.as_str(),
            "premise: {lane} {key}"
        );
    }
    let extra = operator_and_mixed_cells();
    let input = learning_input(&[panel], GLM_MODEL, Some(&extra));

    for (at, window) in EVIDENCE_SETUPS {
        let out = evidence_run("models-evidence", input, window);

        let glm = pane_view(&out, GLM_MODEL);
        let sonnet = pane_view(&out, SONNET_MODEL);
        let bed = pane_view(&out, BED_MODEL);
        let learned = [
            (glm, "compat", "Web search", "Suspected (1 observation)"),
            (glm, "compat", "Computer use", "Possibly ignored"),
            (glm, "compat", "Extended thinking", "Refused"),
            (glm, "compat", "Forced tool choice", "Verified"),
            (glm, "compat", "Output limit", "4,096 tokens"),
            (sonnet, "anthropic", "Output limit", "8,192 tokens"),
            (sonnet, "claude-seat", "Output limit", "Unusable limit"),
        ];
        for (view, lane, name, words) in learned {
            let at = format!("{at} {lane} `{name}`");
            let rows = lane_rows(view, lane);
            let (cap, next) = cap_and_next(rows, name);
            assert_eq!(cap["value"], words, "{at}: {cap:#}");
            assert_eq!(notes_under(rows, name), [STORED_NOTE], "{at}: {rows:#?}");
            assert_note_under(cap, next.expect("a note"), &at);
        }

        let mut unmarked: Vec<(&Value, &str, String)> = vec![
            (sonnet, "anthropic", "Structured output".to_owned()),
            (sonnet, "anthropic", "Computer use".to_owned()),
        ];
        unmarked.extend(
            seeded
                .iter()
                .map(|key| (bed, "bed", routectl_router::capability_label(key))),
        );
        for (view, lane) in [(glm, "compat"), (sonnet, "anthropic"), (bed, "bed")] {
            for name in ["pinned flag", "unsendable flag", "split flag"] {
                unmarked.push((view, lane, name.to_owned()));
            }
        }
        for (view, lane, name) in &unmarked {
            assert_eq!(
                notes_under(lane_rows(view, lane), name),
                Vec::<&str>::new(),
                "{at} {lane} `{name}`: no note: {view:#}"
            );
        }

        let mut stored = 0;
        for pane in out["panes"].as_array().expect("panes") {
            assert_rows_fit(pane, at);
            assert_eq!(pane["faults"], json!([]), "{at}: {pane:#}");
            let text = pane["text"].as_str().expect("the pane text");
            assert!(
                !text.contains("fallback")
                    && !text.contains(LOWERED)
                    && !text.contains(ROUTING_NOTE),
                "{at}: no routing or fallback note: {text}"
            );
            for lane in pane["lanes"].as_array().expect("lanes") {
                stored += lane["rows"]
                    .as_array()
                    .expect("rows")
                    .iter()
                    .filter(|r| r["kind"] == "note" && r["value"] == STORED_NOTE)
                    .count();
            }
        }
        assert_eq!(stored, learned.len(), "{at}: positive control");
    }
}

/// Across polls of the same learned store, learning on, then off, then on
/// again, then a payload with no `learning_enabled` at all, on rows the
/// real builders made with the picked glm model focused: only the round
/// with learning off draws `Stored, not in use` under every learned row
/// (and no other note); the rounds with it on draw the routing notes and
/// the limit's own note, and the round without the field draws the
/// routing notes and no stored note. Values never change, and focus stays
/// on the picked item throughout.
///
/// Mutation check: mark learned rows whatever `learning_enabled` says in
/// modelsCapNote -> red (the rounds with learning on or absent).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_learning_off_marks_follow_the_switch_across_polls() {
    let now = std::time::Instant::now();
    let entries = learning_off_entries(now);
    let on = built_panel_over(config_learning(true), &entries, now);
    let off = built_panel_over(config_learning(false), &entries, now);
    let mut absent = off.clone();
    absent
        .as_object_mut()
        .expect("a panel object")
        .remove("learning_enabled")
        .expect("premise: the panel serves the switch");
    assert_eq!(
        [&on["learning_enabled"], &off["learning_enabled"]],
        [true, false],
        "premise: the served switch"
    );
    let input = learning_input(&[on.clone(), off, on, absent], GLM_MODEL, None);

    let out = evidence_run("models-evidence-swap", input, WIDE);

    let views = out["views"].as_array().expect("views");
    assert_eq!(views.len(), 4, "{out:#}");
    let lowered: &[&str] = &["Higher limits are normally lowered to 4,096"];
    let stored: &[&str] = &[STORED_NOTE];
    let routing: &[&str] = &[ROUTING_NOTE];
    let none: &[&str] = &[];
    let rounds: [[&[&str]; 5]; 4] = [
        [routing, routing, none, none, lowered],
        [stored, stored, stored, stored, stored],
        [routing, routing, none, none, lowered],
        [routing, routing, none, none, none],
    ];
    let names = [
        ("Web search", "Suspected (1 observation)"),
        ("Computer use", "Possibly ignored"),
        ("Extended thinking", "Refused"),
        ("Forced tool choice", "Verified"),
        ("Output limit", "4,096 tokens"),
    ];
    for (i, (view, want)) in views.iter().zip(rounds).enumerate() {
        let at = format!("round {i}");
        assert_eq!(
            view["focused"],
            format!("item {GLM_MODEL}"),
            "{at}: {view:#}"
        );
        assert_eq!(view["pane_upstream"], GLM_MODEL, "{at}: {view:#}");
        assert_eq!(view["faults"], json!([]), "{at}: {view:#}");
        let rows = lane_rows(view, "compat");
        for ((name, words), notes) in names.iter().zip(want) {
            let (cap, _) = cap_and_next(rows, name);
            assert_eq!(cap["value"], *words, "{at} `{name}`: {cap:#}");
            assert_eq!(notes_under(rows, name), notes, "{at} `{name}`: {rows:#?}");
        }
    }
}

/// With no learned entry, learning on and then off, at 720 and 1440 px: the
/// Bedrock pane (whose seed withholds are rows another tier decides) draws
/// the same rows both times, the same `not yet seen` count among them, with
/// no stored note, no fault, and focus kept on the picked item. Positive
/// control: the pane has a `not yet seen` line to compare.
///
/// Mutation check: mark every cell with a layer while learning is off in
/// modelsCapNote (drop the learned-layer test) -> red (the seed rows gain a
/// note in the second round).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_learning_off_with_nothing_learned_marks_nothing() {
    let now = std::time::Instant::now();
    let on = built_panel_over(config_learning(true), &[], now);
    let off = built_panel_over(config_learning(false), &[], now);
    assert_eq!(
        off["learning_enabled"], false,
        "premise: learning off served"
    );
    let input = learning_input(&[on, off], BED_MODEL, None);

    for (at, window) in EVIDENCE_SETUPS {
        let out = evidence_run("models-evidence-swap", input, window);

        let views = out["views"].as_array().expect("views");
        assert_eq!(views.len(), 2, "{at}: {out:#}");
        let shown = |view: &Value| -> Vec<(Value, Value, Value)> {
            lane_rows(view, "bed")
                .iter()
                .map(|r| (r["kind"].clone(), r["name"].clone(), r["value"].clone()))
                .collect()
        };
        assert_eq!(shown(&views[0]), shown(&views[1]), "{at}: {out:#}");
        let unseen: Vec<_> = shown(&views[1])
            .into_iter()
            .filter(|(_, name, _)| name.as_str().is_some_and(|n| n.ends_with(" not yet seen")))
            .collect();
        assert_eq!(unseen.len(), 1, "{at}: positive control: {out:#}");
        for view in views {
            assert_eq!(view["faults"], json!([]), "{at}: {view:#}");
            assert_eq!(
                view["focused"],
                format!("item {BED_MODEL}"),
                "{at}: {view:#}"
            );
            let text = view["text"].as_str().expect("the pane text");
            assert!(!text.contains(STORED_NOTE), "{at}: {text}");
        }
    }
}

// ---- a default withhold under learned evidence with no force ---------------

/// The note under a suspicion on a flag the shipped seed withholds, with
/// learning on.
const DEFAULT_SUSPICION_NOTE: &str = "Learned suspicion does not affect routing";

/// What one capability row of the Bedrock pane should show in a round: its
/// words, whether it is marked, the tier its tooltip credits, and the notes
/// under it.
struct Withheld<'a> {
    words: &'a str,
    unsupported: bool,
    decided_by: &'a str,
    notes: &'a [&'a str],
}

/// The served `(layer, evidence, action)` of the Bedrock lane's `key` cell.
fn served_cell(panel: &Value, key: &str) -> (Value, Value, Value) {
    let lane = bed_lane();
    let cell = panel["rows"]
        .as_array()
        .expect("rows")
        .iter()
        .find(|r| r["lane"] == lane.as_str())
        .unwrap_or_else(|| panic!("no {lane} row"))["capabilities"]
        .as_array()
        .expect("capabilities")
        .iter()
        .find(|c| c["capability"] == key)
        .unwrap_or_else(|| panic!("no {lane} {key} cell"))
        .clone();
    (
        cell["layer"].clone(),
        cell["evidence"].clone(),
        cell["action"].clone(),
    )
}

/// On the Bedrock lane, whose flags the shipped seed withholds, at 720 and
/// 1440 px, on rows the real builders made, served learning on, learning
/// off, then with nothing learned:
/// - learning on, a pending and an advisory suspicion of a seeded flag (each
///   served `withhold` by the seed) read `Withheld by default`, marked, with
///   one note `Learned suspicion does not affect routing`, and their
///   tooltips credit the seed, never the learned tier;
/// - learning off, the same two read `Withheld by default` with `Learned
///   suspicion not in use`, and an explicit learned refusal of the third
///   seeded flag reads `Withheld by default` with `Learned refusal not in
///   use`;
/// - controls: the explicit refusal with learning on stays `Refused`, marked,
///   with `Normally removed before sending`, credited to the learned tier; with nothing learned each seeded
///   flag reads `Withheld by default` with no note; a suspicion of a non-beta
///   capability on the same lane (served action `none`) keeps `Suspected (1
///   observation)` with `Does not affect routing`, or `Stored, not in use`
///   with learning off.
///
/// Each beta row's name is its raw key, set as code; the labelled row's name
/// is a plain span. No row faults, nothing scrolls sideways, and focus stays
/// on the picked item.
///
/// Mutation checks: drop the learning-off arm of modelsIsDefaultWithhold ->
/// red (the learning-off refusal row reads `Refused`); show the learned
/// words as the value again in modelsCellWords -> red (the suspicion rows).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_a_learned_cell_without_force_reads_the_default_withhold() {
    // Arrange
    let now = std::time::Instant::now();
    let seeded = routectl_router::shipped_beta_seed_scope().seeded_keys();
    let [pending_key, advisory_key, refused_key] = [0, 1, 2].map(|i| {
        seeded
            .get(i)
            .unwrap_or_else(|| panic!("premise: the shipped seed names three flags: {seeded:?}"))
            .clone()
    });
    let lane = bed_lane();
    let entries = [
        learned_negative(&lane, &pending_key, Grade::Pending, now),
        learned_negative(&lane, &advisory_key, Grade::Advisory, now),
        learned_negative(&lane, &refused_key, Grade::Explicit, now),
        learned_negative(&lane, "web_search", Grade::Pending, now),
    ];
    let on = built_panel_over(config_learning(true), &entries, now);
    let off = built_panel_over(config_learning(false), &entries, now);
    let bare = built_panel_over(config_learning(true), &[], now);
    let learned = |evidence: &str, action: &str| (json!("learned"), json!(evidence), json!(action));
    for (panel, key, want) in [
        (&on, &pending_key, learned("pending", "withhold")),
        (&on, &advisory_key, learned("advisory", "withhold")),
        (&on, &refused_key, learned("authoritative", "withhold")),
        (&on, &"web_search".to_owned(), learned("pending", "none")),
        (&off, &pending_key, learned("pending", "withhold")),
        (&off, &refused_key, learned("authoritative", "withhold")),
        (&off, &"web_search".to_owned(), learned("pending", "none")),
        (
            &bare,
            &pending_key,
            (json!("seed"), Value::Null, json!("withhold")),
        ),
    ] {
        assert_eq!(served_cell(panel, key), want, "premise: served {key}");
    }
    let input = learning_input(&[on, off, bare], BED_MODEL, None);
    let default = |notes| Withheld {
        words: "Withheld by default",
        unsupported: true,
        decided_by: "seed",
        notes,
    };
    let suspicion_off: &[&str] = &["Learned suspicion not in use"];
    let refusal_off: &[&str] = &["Learned refusal not in use"];
    let rounds: [[(&str, Withheld); 4]; 3] = [
        [
            (&pending_key, default(&[DEFAULT_SUSPICION_NOTE])),
            (&advisory_key, default(&[DEFAULT_SUSPICION_NOTE])),
            (
                &refused_key,
                Withheld {
                    words: "Refused",
                    unsupported: true,
                    decided_by: "learned",
                    notes: &[REMOVED_NOTE],
                },
            ),
            (
                "web_search",
                Withheld {
                    words: "Suspected (1 observation)",
                    unsupported: false,
                    decided_by: "learned",
                    notes: &[ROUTING_NOTE],
                },
            ),
        ],
        [
            (&pending_key, default(suspicion_off)),
            (&advisory_key, default(suspicion_off)),
            (&refused_key, default(refusal_off)),
            (
                "web_search",
                Withheld {
                    words: "Suspected (1 observation)",
                    unsupported: false,
                    decided_by: "learned",
                    notes: &[STORED_NOTE],
                },
            ),
        ],
        [
            (&pending_key, default(&[])),
            (&advisory_key, default(&[])),
            (&refused_key, default(&[])),
            (
                "web_search",
                Withheld {
                    words: "",
                    unsupported: false,
                    decided_by: "",
                    notes: &[],
                },
            ),
        ],
    ];

    for (at, window) in EVIDENCE_SETUPS {
        // Act
        let out = evidence_run("models-evidence-swap", input, window);

        // Assert
        let views = out["views"].as_array().expect("views");
        assert_eq!(views.len(), rounds.len(), "{at}: {out:#}");
        for (i, (view, want)) in views.iter().zip(&rounds).enumerate() {
            let at = format!("{at} round {i}");
            assert_eq!(
                view["focused"],
                format!("item {BED_MODEL}"),
                "{at}: {view:#}"
            );
            assert_eq!(view["faults"], json!([]), "{at}: {view:#}");
            assert_rows_fit(view, &at);
            let rows = lane_rows(view, "bed");
            for (key, want) in want {
                let name = routectl_router::capability_label(key);
                if want.words.is_empty() {
                    assert!(
                        !rows
                            .iter()
                            .any(|r| r["kind"] == "cap" && r["name"] == name.as_str()),
                        "{at}: no `{name}` row with nothing learned: {rows:#?}"
                    );
                    continue;
                }
                let (cap, next) = cap_and_next(rows, &name);
                assert_eq!(cap["value"], want.words, "{at} `{name}`: {cap:#}");
                assert_eq!(
                    cap["unsupported"], want.unsupported,
                    "{at} `{name}`: {cap:#}"
                );
                let title = cap["title"].as_str().expect("a tooltip");
                assert!(
                    title.starts_with(&format!("{key} - ")),
                    "{at} `{name}`: {title}"
                );
                assert!(
                    title.contains(&format!(", decided by {}", want.decided_by))
                        && title.matches(", decided by ").count() == 1,
                    "{at} `{name}`: {title}"
                );
                assert_eq!(
                    notes_under(rows, &name),
                    want.notes,
                    "{at} `{name}`: {rows:#?}"
                );
                if let Some(note) = next.filter(|_| !want.notes.is_empty()) {
                    assert_note_under(cap, note, &at);
                }
                let tag = if name == key.replace('_', " ") {
                    "code"
                } else {
                    "span"
                };
                assert_eq!(cap["name_tag"], tag, "{at} `{name}`: {cap:#}");
            }
        }
        let labelled = cap_and_next(lane_rows(&views[0], "bed"), "Web search").0;
        assert_eq!(
            labelled["name_tag"], "span",
            "{at}: positive control: a labelled row is a span: {labelled:#}"
        );
    }
}

// ---- the Restrictions mark in the list -------------------------------------

/// The rows of one refresh: no override, `entries` resident, and the seat lane
/// healthy, so the sonnet model's two lanes both are.
fn rows_with_a_healthy_seat(
    entries: &[routectl_router::LearnedRegistryEntry],
    now: std::time::Instant,
) -> Value {
    let mut config = crate::handlers::status::panel_fixtures::fixture_config();
    config.capability.overrides.clear();
    let mut rows = built_rows_over(config, entries, now);
    let seat = rows
        .as_array_mut()
        .expect("rows")
        .iter_mut()
        .find(|row| row["lane"] == SEAT_LANE)
        .expect("the seat lane");
    seat["state"] = json!("ok");
    seat["cause_key"] = Value::Null;
    seat["since_ms"] = Value::Null;
    rows
}

/// The list says `Restrictions` on a model with a restricted capability on any
/// lane, beside its health, across refreshes that add and remove it, at every
/// supported size. A refusal on the second of two healthy lanes reads `OK` and
/// `Restrictions`; a broken model keeps its own state words beside the mark; a
/// suspicion alone, and a capability whose nicknames differ, mark nothing. The
/// Bedrock model has no mark for its shipped defaults, each listed in its pane
/// as `Withheld by default`, and gets one while a learned refusal of such a flag
/// acts on its lane.
///
/// The mark is one muted word on the lane count's own line, ending where the
/// state ends, read after the lane count as the item's description and never as
/// its name. No item moves or changes size as it comes and goes.
///
/// Mutation checks: read `cell.action !== 'none'` in modelsIsRestricted -> red
/// (the glm and sonnet rows are marked at once); `every` for `some` in
/// modelsListSub -> red (sonnet's one restricted lane); leave the seed's
/// cells out of the pane's capability rows -> red (the Bedrock pane).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_the_list_marks_restrictions_beside_the_health_state() {
    // Arrange
    let now = std::time::Instant::now();
    let glm_model = "glm-5";
    let seeded = routectl_router::shipped_beta_seed_scope().seeded_keys();
    let seeded_flag = seeded.first().expect("the shipped seed names a flag");
    let free = rows_with_a_healthy_seat(&[], now);
    let restricted = rows_with_a_healthy_seat(
        &[
            learned_negative(SEAT_LANE, "web_search", Grade::Explicit, now),
            learned_negative(GLM_LANE, "forced_tool_choice", Grade::Explicit, now),
            learned_negative(&bed_lane(), seeded_flag, Grade::Explicit, now),
        ],
        now,
    );
    let suspected = rows_with_a_healthy_seat(
        &[
            learned_negative(SEAT_LANE, "web_search", Grade::Pending, now),
            learned_negative(GLM_LANE, "forced_tool_choice", Grade::Advisory, now),
            learned_negative(&bed_lane(), seeded_flag, Grade::Pending, now),
        ],
        now,
    );
    let split = json!([{
        "capability": "split_flag", "verdict": "mixed", "supported": null,
        "layer": null, "action": "mixed"
    }]);
    let input: &'static str = Box::leak(
        format!(
            "window.routectlModels = {{ builtRounds: {}, evidenceModel: {}, firstPane: {}, extraCapabilities: {split} }};",
            Value::from(vec![free, restricted, suspected]),
            json!(SONNET_MODEL),
            json!(BED_MODEL)
        )
        .into_boxed_str(),
    );

    for setup in [&FLOOR, &MIDDLE_SCREEN, &DEFAULT_TEXT, &TEXT_200] {
        let at = setup.name;
        let window = format!("--window-size={},987", setup.width);
        let preferences =
            json!({ "webkit": { "webprefs": { "default_font_size": setup.font_px } } });

        // Act
        let out = browser::run_scenario_in_profile(
            &browser::Scenario {
                name: "models-restrictions",
                hash: "models",
                snippets: Box::leak(vec![input, MODELS_DRIVER].into_boxed_slice()),
                budget_ms: MODELS_BUDGET_MS,
            },
            &[&window],
            &preferences,
        )
        .result;

        // Assert
        let views = out["views"].as_array().expect("views");
        assert_eq!(views.len(), 3, "{at}: {out:#}");
        let item = |view: usize, upstream: &str| -> &Value {
            views[view]["items"]
                .as_array()
                .expect("items")
                .iter()
                .find(|item| item["upstream"] == upstream)
                .unwrap_or_else(|| panic!("{at}: no `{upstream}`: {out:#}"))
        };
        assert_eq!(item(1, SONNET_MODEL)["state"], "OK", "{at}: {out:#}");
        assert_ne!(item(1, glm_model)["state"], "OK", "{at}: premise");
        let first_pane = &out["first_pane"];
        assert_eq!(first_pane["pane_upstream"], BED_MODEL, "{at}: {out:#}");
        let mut listed: Vec<&str> = lane_rows(first_pane, "bed")
            .iter()
            .filter(|row| row["kind"] == "cap" && row["value"] == "Withheld by default")
            .map(|row| row["name"].as_str().expect("a capability name"))
            .collect();
        listed.sort_unstable();
        let mut defaults: Vec<String> = seeded
            .iter()
            .map(|key| routectl_router::capability_label(key))
            .collect();
        defaults.sort_unstable();
        assert_eq!(listed, defaults, "{at}: {first_pane:#}");
        for (upstream, marked) in [
            (SONNET_MODEL, [false, true, false]),
            (glm_model, [false, true, false]),
            (BED_MODEL, [false, true, false]),
        ] {
            let first = item(0, upstream);
            for (round, is_marked) in marked.into_iter().enumerate() {
                let now = item(round, upstream);
                let at = format!("{at}, {upstream}, round {round}: {now:#}");
                let lanes = now["lane_count"].as_str().expect("a lane count");
                let (mark, spoken) = if is_marked {
                    (json!("Restrictions"), format!("{lanes} Restrictions"))
                } else {
                    (Value::Null, lanes.to_owned())
                };
                assert_eq!(now["mark"], mark, "{at}");
                assert_eq!(now["sub_spoken"], spoken, "{at}");
                assert_eq!(now["described_by_sub"], true, "{at}");
                let name = now["name"].as_str().expect("an accessible name");
                assert!(!name.is_empty() && !name.contains("Restrictions"), "{at}");
                for same in [
                    "name",
                    "state",
                    "state_spoken",
                    "lane_count",
                    "box",
                    "side_box",
                    "lanes_box",
                ] {
                    assert_eq!(now[same], first[same], "{at}: {same} moved");
                }
                if is_marked {
                    let (word, count) = (&now["mark_box"], &now["lanes_box"]);
                    assert_eq!(now["mark_color"], out["muted"], "{at}");
                    assert_eq!(now["mark_lines"], 1, "{at}");
                    assert!((edge(word, "top") - edge(count, "top")).abs() < 1.0, "{at}");
                    assert!(edge(word, "left") > edge(count, "right"), "{at}");
                    let end = edge(&now["side_box"], "right");
                    assert!((edge(word, "right") - end).abs() < 1.0, "{at}");
                }
            }
        }
        for view in views {
            assert_eq!(
                view["root_font_px"].as_f64(),
                Some(f64::from(setup.font_px)),
                "{at}"
            );
            assert_eq!(view["page_scrolls_sideways"], false, "{at}: {view:#}");
            assert_eq!(view["scroll_y"], views[0]["scroll_y"], "{at}: {view:#}");
            assert_eq!(view["focused"], format!("item {SONNET_MODEL}"), "{at}");
        }
    }
}
