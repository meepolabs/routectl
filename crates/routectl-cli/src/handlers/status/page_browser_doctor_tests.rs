// The Doctor view in a real headless Chrome: the daemon's needs-attention
// list drawn as Now draws it under its own id prefix, its section head
// carrying the one number that is the tab badge's, the checks' all-clear
// shrunk to a line while anything needs attention, the reachability line in
// plain words, finding remediations whose backtick-quoted
// commands are copyable code with the backticks left out, and a
// model-problem number equal to the Models view's cause lines beside a lane
// number equal to the Models tab badge. `include!`d into a
// child module of `page::tests` beside `browser`; the scenarios live in
// page_browser_doctor_driver.js.

use serde_json::{Value, json};

use crate::commands::doctor::SeatFix;
use crate::handlers::status::panel_fixtures::{FIXTURE_NOW_MS, fixture_config};
use crate::handlers::status::ui_case_fixtures::{CaseSource, UiCase};

const DOCTOR_DRIVER: &str = include_str!("page_browser_doctor_driver.js");

const DOCTOR_BUDGET_MS: u64 = 40_000;

fn doctor_scenario(name: &'static str, hash: &'static str, row: Option<Value>) -> Value {
    let snippets: &'static [&'static str] = match row {
        Some(row) => {
            let set = format!("window.routectlDoctorRow = {row};");
            Box::leak(vec![&*Box::leak(set.into_boxed_str()), DOCTOR_DRIVER].into_boxed_slice())
        }
        None => Box::leak(vec![DOCTOR_DRIVER].into_boxed_slice()),
    };
    browser::run_scenario(&browser::Scenario {
        name,
        hash,
        snippets,
        budget_ms: DOCTOR_BUDGET_MS,
    })
    .result
}

fn keys_of(drawn: &Value, prefix: &str) -> Vec<String> {
    drawn
        .as_array()
        .expect("items drawn")
        .iter()
        .map(|item| {
            assert_eq!(item["prefix"], prefix, "{item:#}");
            item["key"].as_str().expect("a key").to_string()
        })
        .collect()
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

/// From one attention payload, Now and Doctor draw the same items in the
/// same order, each under its own id prefix, so no id appears twice on the
/// page. Doctor's tally sits in its "Needs attention" section head, one
/// figure per active severity, which sum to its tab badge and the daemon's
/// active tally (broken + degraded); no headline card is drawn
/// above it, and the Fail/Warn/Pass headline is gone while the report's
/// findings still render (positive control). Served an empty panel, the head
/// reads the figure 0 beside a hidden badge, as one line with no "Nothing needs
/// attention now." under it. The page draws a zero count as no badge at all,
/// so the hidden badge's own text is empty: a hidden badge still holding the
/// earlier count would disagree with the head.
///
/// Mutation checks: pass 'now' as the Doctor prefix -> red (duplicate ids);
/// add `counts.recovered` to the head count -> red; pass attentionClear() as
/// the Doctor section's lead -> red (the healthy case is two lines); keep the
/// label when `setTabBadge` hides a badge -> red (the hidden badge still
/// reads the earlier count).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_doctor_lists_now_items_under_its_own_ids_and_heads_them_with_the_badge() {
    let out = doctor_scenario("doctor-same-list", "now", None);

    let now = keys_of(&out["now"], "now");
    let doctor = keys_of(&out["doctor"], "doctor");
    let served: Vec<String> = out["served_keys"]
        .as_array()
        .expect("served keys")
        .iter()
        .map(|k| id_key(k.as_str().expect("a key")))
        .collect();
    assert!(served.len() > 1, "positive control: several items: {out:#}");
    assert_eq!(doctor, now, "{out:#}");
    assert_eq!(doctor, served, "{out:#}");
    assert_eq!(out["duplicate_ids"], json!([]), "{out:#}");
    let counts = &out["served_counts"];
    let broken = counts["broken"].as_u64().expect("broken");
    let active = broken + counts["degraded"].as_u64().expect("degraded");
    assert!(active > 0, "positive control: active items: {out:#}");
    assert!(
        counts["recovered"].as_u64().expect("recovered") > 0,
        "positive control: a recovered item the count leaves out: {out:#}"
    );
    let head = &out["active"];
    assert_eq!(head["count"], active.to_string(), "{out:#}");
    assert_eq!(head["badge"], head["count"], "{out:#}");
    assert_eq!(head["badge_text"], head["count"], "{out:#}");
    assert_eq!(head["badge_hidden"], false, "{out:#}");
    let degraded = counts["degraded"].as_u64().expect("degraded");
    let mut expected = Vec::new();
    let mut name = String::from("Needs attention");
    for (severity, n) in [("broken", broken), ("degraded", degraded)] {
        if n > 0 {
            expected.push(json!({ "severity": severity, "figure": n.to_string() }));
            name.push_str(&format!(" {n} {severity}"));
        }
    }
    assert_eq!(head["parts"], json!(expected), "{out:#}");
    assert_eq!(head["name"], name, "{out:#}");
    assert_eq!(head["head_lines"], 1, "{out:#}");
    assert_eq!(out["old_headline_unit"], false, "{out:#}");
    let text = out["doctor_text"].as_str().expect("doctor text");
    assert!(!text.contains("item needs attention"), "{out:#}");
    assert!(!text.contains("items need attention"), "{out:#}");
    assert!(
        out["doctor_findings"].as_u64().expect("findings") > 0,
        "positive control: the report's findings still render: {out:#}"
    );

    let healthy = &out["healthy"];
    assert_eq!(healthy["count"], "0", "{out:#}");
    assert_eq!(
        healthy["badge"],
        Value::Null,
        "the badge hides at zero: {out:#}"
    );
    assert_eq!(healthy["badge_hidden"], true, "{out:#}");
    assert_eq!(
        healthy["badge_text"], "",
        "a zero count is no badge, with no earlier count left in it: {out:#}"
    );
    assert_eq!(healthy["name"], "Needs attention 0", "{out:#}");
    assert_eq!(
        healthy["parts"],
        json!([{ "severity": "none", "figure": "0" }]),
        "{out:#}"
    );
    assert_eq!(healthy["head_lines"], 1, "{out:#}");
    assert_eq!(healthy["clear_line"], 0, "{out:#}");
    assert_eq!(
        out["healthy_text"], "Needs attention 0",
        "one line: {out:#}"
    );
}

/// Doctor's attention list draws a recovered item as Now does: one line of
/// subject, cause and age with no fix command and no raw token, spoken the
/// same, though the daemon sent both; an active item beside it keeps its
/// fix as code (positive control).
///
/// Mutation check: draw the recovered item through the active card path in
/// attentionItem -> red (its fix and raw token are drawn).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_doctor_draws_a_recovered_item_as_one_line() {
    let out = doctor_scenario("doctor-recovered-form", "now", None);
    let served = &out["served"];
    let items = out["items"].as_array().expect("doctor items");
    let fix = served["fix"].as_str().expect("the served fix");
    let raw = served["raw_token"].as_str().expect("the served token");

    let recovered: Vec<&Value> = items
        .iter()
        .filter(|i| {
            i["class_name"]
                .as_str()
                .is_some_and(|c| c.contains("--recovered"))
        })
        .collect();
    assert_eq!(recovered.len(), 1, "{out:#}");
    let line = recovered[0];
    for reading in ["shown", "name"] {
        let text = line[reading].as_str().expect("text read");
        assert!(
            text.contains(served["subject"].as_str().expect("a subject")),
            "{line:#}"
        );
        assert!(
            text.contains(served["cause"].as_str().expect("a cause")),
            "{line:#}"
        );
        assert!(text.contains("recovered "), "{line:#}");
        assert!(
            !text.contains(fix) && !text.contains(raw),
            "{reading}: {line:#}"
        );
    }
    assert_eq!(line["codes"], json!([]), "{line:#}");
    assert!(
        items
            .iter()
            .any(|i| i["codes"].as_array().is_some_and(|c| !c.is_empty())),
        "positive control: an active item keeps its fix: {out:#}"
    );
}

/// While the attention list has items and every check passed, the checks'
/// all-clear is one line about Doctor's own checks and no all-clear card is
/// drawn; once nothing needs attention, the "Every check passed" card is
/// back, its title alone, and the line is gone. The passing checks stay
/// behind their disclosure in both states.
///
/// The line is prose, so it is set in the page's UI sans, not monospace.
///
/// Mutation checks: drop the doctorChecksLine return from doctorAllClear
/// (always draw the card) -> red (the active case draws the card); drop the
/// `font-family` from `.docchecks` -> red (the line is mono).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_doctor_shrinks_the_checks_all_clear_while_anything_needs_attention() {
    let out = doctor_scenario("doctor-checks-card", "doctor", None);

    let active = &out["active"];
    assert!(
        active["badge"].as_str().is_some_and(|b| b != "0"),
        "premise: something needs attention: {out:#}"
    );
    assert_eq!(active["findings"], 0, "premise: no failing check: {out:#}");
    assert_eq!(active["line"], "No check reported a problem.", "{out:#}");
    assert_prose_font(active);
    assert_eq!(active["cards"], json!([]), "{out:#}");
    assert_eq!(active["passes"], "1 check passed", "{out:#}");

    let healthy = &out["healthy"];
    assert_eq!(
        healthy["badge"],
        Value::Null,
        "premise: nothing active: {out:#}"
    );
    assert_eq!(healthy["line"], Value::Null, "{out:#}");
    assert_eq!(healthy["cards"], json!(["Every check passed"]), "{out:#}");
    assert_eq!(healthy["card_text"], "Every check passed", "{out:#}");
    assert_eq!(healthy["passes"], "1 check passed", "{out:#}");
}

/// A Doctor prose line computes to the page's UI font family, which is a
/// sans stack and not the monospace one.
fn assert_prose_font(report: &Value) {
    let ui = report["ui_font"].as_str().expect("the page's UI font");
    assert!(
        ui.contains("sans-serif") && !ui.contains("monospace"),
        "premise: the body font is the UI sans: {report:#}"
    );
    assert_eq!(report["line_font"], ui, "{report:#}");
}

fn reach(state_key: &str, verdict: &str) -> Value {
    json!({ "state_key": state_key, "reachability": verdict })
}

/// The lanes since start read as one verdict per row under the lead
/// `Lanes since start`: `Reachable`, `Degraded`, `Not used yet` in that
/// order, each label beside its count on one line, the counts right-aligned
/// on one edge. A verdict no lane holds keeps its row at a faint zero. That
/// the verdicts come from real traffic, with no test request sent, is the
/// block's title and is spoken with it. A verdict this build does not know is
/// not dropped from the count: the doctor section stops drawing and says it
/// could not read the payload. The counts are figures in the page's UI sans
/// with tabular digits, not monospace.
///
/// Mutation checks: map `unknown` to `unknown` in REACH_LABELS -> red (the
/// row reads `unknown`); skip a verdict whose count is zero in reachRows ->
/// red (two rows); let validatedReport accept any reachability token -> red
/// (the unknown verdict is drawn past); drop `font-variant-numeric` from
/// `.docreach-value` -> red (the figures are proportional); drop the
/// `.docreach-list` grid -> red (the labels and counts stack).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_doctor_reachability_reads_one_count_per_row() {
    let out = doctor_scenario(
        "doctor-reach",
        "doctor",
        Some(json!({
            "reachability": [
                reach("a", "unknown"),
                reach("b", "reachable"),
                reach("c", "unknown"),
            ],
            "next": [reach("a", "reachable"), reach("b", "rerouted")],
        })),
    );

    let source = "from real traffic; Doctor sends no test requests";
    assert_eq!(out["lead"], "Lanes since start", "{out:#}");
    let rows = out["rows"].as_array().expect("reach rows");
    let read: Vec<(&str, &str, bool)> = rows
        .iter()
        .map(|r| {
            (
                r["label"].as_str().expect("label"),
                r["value"].as_str().expect("value"),
                r["zero"] == true,
            )
        })
        .collect();
    assert_eq!(
        read,
        vec![
            ("Reachable", "1", false),
            ("Degraded", "0", true),
            ("Not used yet", "2", false)
        ],
        "{out:#}"
    );
    for row in rows {
        assert_eq!(row["same_line"], true, "label beside its count: {out:#}");
    }
    let tops: Vec<i64> = rows
        .iter()
        .map(|r| r["top"].as_i64().expect("top"))
        .collect();
    assert!(
        tops.windows(2).all(|w| w[0] < w[1]),
        "one row each: {out:#}"
    );
    let rights: std::collections::BTreeSet<i64> = rows
        .iter()
        .map(|r| r["value_right"].as_i64().expect("right"))
        .collect();
    assert_eq!(rights.len(), 1, "counts right-aligned on one edge: {out:#}");
    assert_eq!(out["title"], source, "{out:#}");
    assert!(
        out["name"]
            .as_str()
            .is_some_and(|n| n.ends_with(&format!("({source})"))),
        "{out:#}"
    );
    assert_prose_font(&out);
    assert_eq!(out["figures"], "tabular-nums", "{out:#}");
    assert_eq!(out["after_error"], true, "{out:#}");
    let after = out["after"].as_str().expect("section text");
    assert!(!after.contains("Lanes since start"), "{out:#}");
}

fn warn(detail: &str, remediation: &str) -> Value {
    json!({
        "section": "config",
        "name": detail,
        "status": "Warn",
        "detail": detail,
        "remediation": remediation,
    })
}

/// The remediation rows, each taken from the doctor's own sentence
/// builders where one quotes a command: one quoted command, two quoted
/// tokens, a single unbalanced backtick, and none.
fn remediation_rows() -> Vec<Value> {
    let login = SeatFix::of(&fixture_config(), "claude-seat").remediation();
    let unknown = SeatFix::for_oauth_ref("claude-seat", "credential", "nosuch".to_string(), None)
        .remediation();
    vec![
        warn("one quoted command", &login),
        warn("two quoted tokens", &unknown),
        warn(
            "unbalanced",
            "run `routectl doctor after editing the config",
        ),
        warn("plain", "remove the old folder"),
    ]
}

fn card<'a>(out: &'a Value, detail: &str) -> &'a Value {
    out["cards"]
        .as_array()
        .expect("cards")
        .iter()
        .find(|c| c["detail"] == detail)
        .unwrap_or_else(|| panic!("no card `{detail}`: {out:#}"))
}

fn served_remediation(out: &Value, detail: &str) -> String {
    out["served"]
        .as_array()
        .expect("served findings")
        .iter()
        .find(|f| f["detail"] == detail)
        .and_then(|f| f["remediation"].as_str())
        .unwrap_or_else(|| panic!("no served `{detail}`: {out:#}"))
        .to_string()
}

/// A quoted command in a remediation is a focusable code element whose text
/// carries no backtick, while the payload's remediation keeps its backticks
/// and the card reads as the sentence with them dropped. A remediation with
/// one unbalanced backtick, or none, is plain text with no code element. Every
/// attention fix on the view is a focusable code element with no backtick.
///
/// Mutation check: draw every remediation as plain text in
/// remediationText -> red (the quoted rows carry no code element).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_doctor_remediations_show_quoted_commands_bare() {
    let rows = remediation_rows();
    let out = doctor_scenario(
        "doctor-remediations",
        "doctor",
        Some(json!({ "findings": rows })),
    );

    assert_eq!(out["findings_title"], "Findings", "{out:#}");
    assert_eq!(out["findings_hint"], Value::Null, "{out:#}");
    for (detail, spans) in [("one quoted command", 1), ("two quoted tokens", 2)] {
        let served = served_remediation(&out, detail);
        let shown = card(&out, detail);
        assert_eq!(
            shown["label"], "Fix",
            "one word with Now and Accounts: {shown:#}"
        );
        assert!(
            served.contains('`'),
            "the payload keeps its backticks: {served}"
        );
        assert_eq!(shown["text"], served.replace('`', ""), "{shown:#}");
        let quoted: Vec<&str> = served.split('`').skip(1).step_by(2).collect();
        let codes = shown["codes"].as_array().expect("codes");
        assert_eq!(codes.len(), spans, "{shown:#}");
        for (code, want) in codes.iter().zip(&quoted) {
            assert_eq!(code["text"], *want, "{shown:#}");
            assert_eq!(code["tab_index"], 0, "{shown:#}");
        }
    }
    assert!(
        card(&out, "one quoted command")["codes"][0]["text"]
            .as_str()
            .is_some_and(|t| t.starts_with("routectl login ")),
        "{out:#}"
    );
    for detail in ["unbalanced", "plain"] {
        let shown = card(&out, detail);
        assert_eq!(shown["text"], served_remediation(&out, detail), "{shown:#}");
        assert_eq!(shown["codes"], json!([]), "{shown:#}");
    }
    let fixes = out["fixes"].as_array().expect("fixes");
    assert!(
        !fixes.is_empty(),
        "positive control: attention fixes drawn: {out:#}"
    );
    for fix in fixes {
        assert_eq!(fix["tag"], "code", "{fix:#}");
        assert_eq!(fix["tab_index"], 0, "{fix:#}");
        assert!(
            !fix["text"].as_str().expect("fix text").contains('`'),
            "{fix:#}"
        );
    }
}

/// On one aggregate fixture the Doctor tab's model-problem number is the
/// number of cause lines the Models view draws, and the lane number beside
/// it is the Models tab badge. The passthrough hop case carries three lanes
/// under one cause, so the two numbers differ there (premise asserted on the
/// served rows), and the line names both units, each in its own number.
///
/// Mutation checks: count rows with a cause_key instead of distinct cause
/// groups in doctorModelProblemsSection -> red (3 against 1); draw the cause
/// count as the lane number -> red (1 against the badge's 3).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_doctor_model_problems_equal_the_models_cause_lines_and_badge() {
    let out = browser::run_case_scenario(
        &browser::Scenario {
            name: "doctor-model-problems",
            hash: "models",
            snippets: &[DOCTOR_DRIVER],
            budget_ms: DOCTOR_BUDGET_MS,
        },
        browser::CaseServed {
            source: CaseSource::open(UiCase::PassthroughHop, FIXTURE_NOW_MS, "127.0.0.1:8787"),
            now_ms: Some(FIXTURE_NOW_MS),
        },
    )
    .result;

    let rows = out["served_rows"].as_array().expect("served models rows");
    let with_cause: Vec<&str> = rows
        .iter()
        .filter_map(|row| row["cause_key"].as_str())
        .collect();
    let distinct: std::collections::BTreeSet<&str> = with_cause.iter().copied().collect();
    assert!(
        with_cause.len() > distinct.len(),
        "premise: more problem lanes than causes: {out:#}"
    );
    let lines = out["cause_lines"].as_u64().expect("cause lines");
    assert!(
        lines > 0,
        "positive control: Models draws a cause line: {out:#}"
    );
    assert_eq!(lines, distinct.len() as u64, "{out:#}");
    assert_eq!(out["doctor_count"], lines.to_string(), "{out:#}");
    let not_ok = rows.iter().filter(|row| row["state"] != "ok").count();
    assert!(
        not_ok > distinct.len(),
        "premise: more lanes not ok than causes: {out:#}"
    );
    assert_eq!(out["models_badge"], not_ok.to_string(), "{out:#}");
    assert_eq!(out["doctor_lanes"], out["models_badge"], "{out:#}");
    assert_eq!(
        out["doctor_line"],
        format!("{lines} model problem ({not_ok} lanes) - See Models"),
        "{out:#}"
    );
    assert_eq!(out["link_action"], "models", "{out:#}");
}

/// The windows the pass column check runs at.
const PASS_COLUMN_WINDOWS: [&str; 2] = ["--window-size=1440,900", "--window-size=720,900"];

/// On the dense case, with every passed-check kind open, every check name in
/// a kind starts at one left edge, whether it stands beside its own sentence
/// or under a sentence it shares, and every single check's sentence sits on
/// its name's line, starting at one x right of the names. A shared sentence is a sub-heading: it sits
/// above the names that share it, starting at their left edge, in a color
/// other than theirs, and is never itself a name. The Output limits rows
/// show the report's sentences byte for byte, grouped by sentence as
/// served. The page never scrolls sideways. Positive control: the dense report has kinds with
/// both a single check and a shared sentence (`no default limit` among the
/// shared ones).
///
/// Mutation checks: drop `grid-template-columns: subgrid` from `.docpass`
/// -> red (a single check's sentence drops under its name);
/// put the shared names back in their own `docpass-names` grid beside the
/// sentence -> red (names beside, not under, the sentence); give
/// `.docpass--shared > .docpass-sentence` the name color -> red (not a
/// sub-heading).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_doctor_pass_subjects_share_one_left_column() {
    for window in PASS_COLUMN_WINDOWS {
        let out = browser::run_case_scenario_with(
            &browser::Scenario {
                name: "doctor-pass-columns",
                hash: "doctor",
                snippets: &[DOCTOR_DRIVER],
                budget_ms: DOCTOR_BUDGET_MS,
            },
            browser::CaseServed {
                source: CaseSource::open(UiCase::Dense, FIXTURE_NOW_MS, "127.0.0.1:8787"),
                now_ms: Some(FIXTURE_NOW_MS),
            },
            &[window],
        )
        .result;

        let sections = out["sections"].as_array().expect("pass sections");
        let mut mixed = 0;
        let mut shared_sentences = Vec::new();
        for section in sections {
            let lefts: Vec<i64> = section["name_lefts"]
                .as_array()
                .expect("name lefts")
                .iter()
                .map(|l| l.as_i64().expect("a left edge"))
                .collect();
            assert!(
                lefts.iter().all(|l| (l - lefts[0]).abs() <= 1),
                "{window}: `{}` names start at {lefts:?}",
                section["id"]
            );
            let rows = section["rows"].as_array().expect("rows");
            let single_lefts: Vec<i64> = rows
                .iter()
                .filter(|r| r["sentence"].is_null() && !r["detail_box"].is_null())
                .map(|r| {
                    let (name, detail) = (&r["name_boxes"][0], &r["detail_box"]);
                    let top = |b: &Value| b["top"].as_i64().expect("top");
                    assert!(
                        (top(name) - top(detail)).abs() <= 4,
                        "{window}: a sentence not beside its name: {r:#}"
                    );
                    detail["left"].as_i64().expect("left")
                })
                .collect();
            assert!(
                single_lefts
                    .iter()
                    .all(|l| (l - single_lefts[0]).abs() <= 1 && *l > lefts[0]),
                "{window}: `{}` sentences start at {single_lefts:?}",
                section["id"]
            );
            let shared: Vec<&Value> = rows.iter().filter(|r| !r["sentence"].is_null()).collect();
            if shared.len() < rows.len() && !shared.is_empty() {
                mixed += 1;
            }
            for row in shared {
                let sentence = &row["sentence"];
                let detail = row["detail"].as_str().expect("a shared sentence");
                shared_sentences.push(detail.to_owned());
                let names = row["names"].as_array().expect("names");
                assert!(names.len() > 1, "{window}: {row:#}");
                assert!(
                    !names.iter().any(|n| n == detail),
                    "{window}: the sentence is a row label: {row:#}"
                );
                assert_ne!(
                    row["sentence_color"], row["name_color"],
                    "{window}: the sentence is not muted: {row:#}"
                );
                assert!(
                    (sentence["left"].as_i64().expect("left") - lefts[0]).abs() <= 1,
                    "{window}: the sentence starts off the names' edge: {row:#}"
                );
                let mut above = sentence["bottom"].as_i64().expect("bottom");
                for name in row["name_boxes"].as_array().expect("name boxes") {
                    let top = name["top"].as_i64().expect("top");
                    assert!(
                        top >= above - 1,
                        "{window}: a name not on its own row: {row:#}"
                    );
                    above = name["bottom"].as_i64().expect("bottom");
                }
            }
        }
        assert!(
            mixed >= 1,
            "positive control: {window}: a kind with both row shapes: {out:#}"
        );
        assert!(
            shared_sentences.iter().any(|s| s == OWN_LIMIT),
            "positive control: {window}: `{OWN_LIMIT}` is shared: {out:#}"
        );
        assert_eq!(
            drawn_rows(&out, "knobs"),
            served_rows(&out, "knobs"),
            "{window}: the Output limits sentences as served"
        );
        assert_eq!(out["page_scrolls_sideways"], false, "{window}: {out:#}");
    }
}

/// A kind's drawn rows as (sentence, names) pairs, sorted.
fn drawn_rows(out: &Value, section: &str) -> Vec<(String, Vec<String>)> {
    let id = format!("doctor-passes-{}", id_key(section));
    let kind = out["sections"]
        .as_array()
        .expect("sections")
        .iter()
        .find(|k| k["id"] == id)
        .unwrap_or_else(|| panic!("no kind {id}: {out:#}"));
    kind["rows"]
        .as_array()
        .expect("rows")
        .iter()
        .map(|r| {
            let names = r["names"].as_array().expect("names");
            (
                r["detail"].as_str().expect("a sentence").to_owned(),
                names
                    .iter()
                    .map(|n| n.as_str().expect("name").to_owned())
                    .collect(),
            )
        })
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// A section's served passes grouped by exact sentence, a set of
/// (sentence, names) pairs sorted, so page order does not enter.
fn served_rows(out: &Value, section: &str) -> Vec<(String, Vec<String>)> {
    let mut groups: Vec<(String, Vec<String>)> = Vec::new();
    for f in out["served"].as_array().expect("served findings") {
        if f["section"] != section || f["status"] != "Pass" {
            continue;
        }
        let detail = f["detail"].as_str().expect("detail").to_owned();
        let name = f["name"].as_str().expect("name").to_owned();
        match groups.iter_mut().find(|(d, _)| *d == detail) {
            Some((_, names)) => names.push(name),
            None => groups.push((detail, vec![name])),
        }
    }
    assert!(
        groups.len() > 1,
        "premise: `{section}` passes served: {out:#}"
    );
    groups.sort();
    groups
}

/// Whether `text` holds a word character, a comma, a space and a word
/// character in a row: the shape of a comma-joined list.
fn is_comma_list(text: &str) -> bool {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let chars: Vec<char> = text.chars().collect();
    chars
        .windows(4)
        .any(|w| word(w[0]) && w[1] == ',' && w[2] == ' ' && word(w[3]))
}

fn check(section: &str, name: &str, status: &str, detail: &str) -> Value {
    json!({
        "section": section,
        "name": name,
        "status": status,
        "detail": detail,
        "remediation": if status == "Pass" { Value::Null } else { json!("fix it") },
    })
}

/// The exact sentence `routectl doctor` writes for a model on the
/// Anthropic-shape egress baseline (commands/doctor/sections.rs).
const SHARED_LIMIT: &str = "sends 64000 when the client sets no limit; set max_output_tokens on \
                            a model whose ceiling is lower";
const OWN_LIMIT: &str = "no default limit";
/// A sentence in the long form that names its own subject: grouping never
/// cuts it apart, so it stays one entry under its one name.
const SUBJECT_IN_SENTENCE: &str =
    "max_output_tokens 32000 (model-config) -- kind openai-compat upstream big-model";

/// A report in the server's order (section, then name): four sections of
/// passes, one sentence shared by three output-limit checks and by both
/// logins, unique sentences beside them (one in the long form that names its
/// own subject), a section this build has no name
/// for, and two warnings and a failure, one of which repeats a pass sentence.
fn pass_kind_rows() -> Vec<Value> {
    vec![
        check(
            "alpha",
            "new check",
            "Pass",
            "a section this build does not name",
        ),
        check("auth", "anthropic#a", "Pass", "logged in"),
        check("auth", "anthropic#b", "Pass", "logged in"),
        check("auth", "expired-seat", "Warn", "access token expired"),
        check(
            "inventory",
            "gemini",
            "Pass",
            "credential present and usable (gemini)",
        ),
        check("knobs", "big", "Pass", SUBJECT_IN_SENTENCE),
        check("knobs", "fast", "Pass", SHARED_LIMIT),
        check("knobs", "local", "Pass", OWN_LIMIT),
        check("knobs", "mid", "Pass", SHARED_LIMIT),
        check("knobs", "slow", "Pass", SHARED_LIMIT),
        check("knobs", "warned-model", "Fail", SHARED_LIMIT),
        check("knobs", "zz-warned", "Warn", "ceiling unknown"),
    ]
}

/// The passed checks read as one closed line per kind, its plain name and
/// count, in the order `routectl doctor` prints its sections (a section the
/// page has no name for last, under its own token), totalling "N checks
/// passed". Opened, a kind lists one row per sentence: a sentence several
/// checks share is shown once, as a sub-heading above the names that share
/// it, one name per row, and a unique one beside its check's name, which
/// comes first. No subject element anywhere on Doctor reads as a
/// comma-joined list. A warning or a failure is never in the list, even one
/// whose sentence a pass shares. Every entry of an open kind sits on one left
/// edge; at 1440 px a sentence, single or shared, is no wider than 46rem.
/// The disclosure starts
/// closed with every kind closed; with two kinds opened, both and the
/// disclosure stay open across two refreshes.
///
/// The findings are grouped by kind under the same names and in the same
/// order as the passed checks (Logins before Output limits, though the
/// failure sorts first by severity), a failure ahead of a warning in a kind.
/// A finding kind's heading is set in the size and weight of a passed kind's
/// name, in sentence case.
///
/// Mutation checks: key passKindGroups' sentences by name instead of detail
/// -> red (the shared sentence is drawn three times); drop the Pass filter
/// (pass report.findings to doctorPasses) -> red (warned-model is listed,
/// the knobs count reads 4); drop keepOpenState's assignment -> red (the
/// opened kinds close); swap two PASS_KINDS rows -> red (order); remove the
/// sentence cap (`.docpass-name + .docpass-detail`) -> red (a single
/// check's sentence is wider than 46rem); join the shared names into one docpass-name in doctorPassEntry -> red (one
/// element, a comma list); drop inKindOrder in findingKindGroups -> red
/// (Output limits heads the findings); drop `.dockind-title` from the
/// shared kind heading rule -> red (the finding heading is the small h3).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_doctor_passed_checks_group_by_kind_and_state_a_shared_sentence_once() {
    let open_ids = [
        format!("doctor-passes-{}", id_key("knobs")),
        format!("doctor-passes-{}", id_key("auth")),
    ];
    let row = json!({ "findings": pass_kind_rows(), "open": open_ids });
    let set: &'static str =
        Box::leak(format!("window.routectlDoctorRow = {row};").into_boxed_str());
    let snippets: &'static [&'static str] = Box::leak(vec![set, DOCTOR_DRIVER].into_boxed_slice());
    let out = browser::run_scenario_with(
        &browser::Scenario {
            name: "doctor-pass-kinds",
            hash: "doctor",
            snippets,
            budget_ms: DOCTOR_BUDGET_MS,
        },
        &["--window-size=1440,900"],
    )
    .result;
    assert_eq!(out["inner_width"], 1440, "{out:#}");

    let rows = pass_kind_rows();
    let passes: Vec<&Value> = rows.iter().filter(|f| f["status"] == "Pass").collect();
    assert_eq!(
        out["summary"],
        format!("{} checks passed", passes.len()),
        "{out:#}"
    );

    let closed = &out["closed"];
    assert_eq!(closed["open"], false, "{out:#}");
    let kinds = closed["kinds"].as_array().expect("kinds");
    let read: Vec<(String, String)> = kinds
        .iter()
        .map(|k| {
            assert_eq!(k["open"], false, "every kind starts closed: {k:#}");
            (
                k["summary"].as_str().expect("summary").to_string(),
                k["count"].as_str().expect("count").to_string(),
            )
        })
        .collect();
    let want: Vec<(String, String)> = [
        ("Providers", "inventory"),
        ("Logins", "auth"),
        ("Output limits", "knobs"),
        ("alpha", "alpha"),
    ]
    .iter()
    .map(|(label, section)| {
        let n = passes.iter().filter(|f| f["section"] == *section).count();
        (format!("{label} {n}"), n.to_string())
    })
    .collect();
    assert_eq!(read, want, "{out:#}");

    let passes_text = out["passes_text"].as_str().expect("passes text");
    let findings = out["findings_text"].as_array().expect("finding cards");
    for name in ["warned-model", "expired-seat"] {
        assert!(
            findings
                .iter()
                .any(|card| card.as_str().is_some_and(|t| t.contains(name))),
            "positive control: `{name}` is drawn as a finding: {out:#}"
        );
        assert!(
            !passes_text.contains(name),
            "`{name}` in the passed list: {out:#}"
        );
    }
    assert!(!passes_text.contains("access token expired"), "{out:#}");
    assert_eq!(
        out["finding_kinds"],
        json!([
            {
                "id": format!("doctor-findings-{}", id_key("auth")),
                "title": "Logins",
                "names": ["expired-seat"],
            },
            {
                "id": format!("doctor-findings-{}", id_key("knobs")),
                "title": "Output limits",
                "names": ["warned-model", "zz-warned"],
            },
        ]),
        "{out:#}"
    );

    let heading = &out["heading_type"];
    assert!(
        !heading["finding"].is_null(),
        "premise: a finding kind heading: {out:#}"
    );
    assert_eq!(heading["finding"], heading["pass"], "{out:#}");
    assert_eq!(heading["finding"]["transform"], "none", "{out:#}");

    let opened = out["opened"].as_array().expect("opened kinds");
    let kind = |section: &str| {
        let id = format!("doctor-passes-{}", id_key(section));
        opened
            .iter()
            .find(|k| k["id"] == id)
            .unwrap_or_else(|| panic!("no kind {id}: {out:#}"))
    };
    let knobs = kind("knobs")["entries"].as_array().expect("knob entries");
    let shared: Vec<&Value> = knobs
        .iter()
        .filter(|e| e["detail"] == SHARED_LIMIT)
        .collect();
    assert_eq!(shared.len(), 1, "the shared sentence once: {out:#}");
    assert_eq!(
        shared[0]["names"],
        json!(["fast", "mid", "slow"]),
        "{out:#}"
    );
    assert_eq!(shared[0]["detail_first"], true, "{out:#}");
    assert_eq!(shared[0]["shared"], true, "{out:#}");
    let mut above = shared[0]["detail_bottom"].as_i64().expect("detail bottom");
    for top in shared[0]["name_tops"].as_array().expect("name tops") {
        let top = top.as_i64().expect("top");
        assert!(
            top >= above,
            "names one per row under the sentence: {out:#}"
        );
        above = top + 1;
    }
    let own: Vec<&Value> = knobs.iter().filter(|e| e["detail"] == OWN_LIMIT).collect();
    assert_eq!(own.len(), 1, "{out:#}");
    assert_eq!(own[0]["names"], json!(["local"]), "{out:#}");
    assert_eq!(
        own[0]["detail_first"], false,
        "a unique sentence follows its name: {out:#}"
    );
    let long: Vec<&Value> = knobs
        .iter()
        .filter(|e| e["detail"] == SUBJECT_IN_SENTENCE)
        .collect();
    assert_eq!(long.len(), 1, "{out:#}");
    assert_eq!(long[0]["names"], json!(["big"]), "{out:#}");
    assert_eq!(knobs.len(), 3, "{out:#}");
    let auth = kind("auth")["entries"].as_array().expect("auth entries");
    assert_eq!(auth.len(), 1, "{out:#}");
    assert_eq!(
        auth[0]["names"],
        json!(["anthropic#a", "anthropic#b"]),
        "{out:#}"
    );
    let subjects = out["subject_texts"].as_array().expect("subject texts");
    assert!(
        subjects.len() >= 6,
        "positive control: subjects drawn: {out:#}"
    );
    for text in subjects {
        let text = text.as_str().expect("text");
        assert!(!is_comma_list(text), "comma list `{text}`: {out:#}");
    }

    let prose = 46.0 * 16.0;
    for entry in own.iter().chain(&long).chain(&shared) {
        let w = entry["detail_width"]
            .as_f64()
            .expect("an open entry's sentence width");
        assert!(w > 0.0 && w <= prose, "a sentence is {w}px: {out:#}");
    }
    for section in ["knobs", "auth"] {
        let k = kind(section);
        assert_eq!(k["open"], true, "{k:#}");
        let lefts: std::collections::BTreeSet<i64> = k["entries"]
            .as_array()
            .expect("entries")
            .iter()
            .map(|e| e["left"].as_i64().expect("left"))
            .collect();
        assert_eq!(lefts.len(), 1, "one column: {k:#}");
    }

    let after = &out["after"];
    assert_eq!(after["open"], true, "the disclosure stays open: {out:#}");
    let still: Vec<(&str, bool)> = after["kinds"]
        .as_array()
        .expect("kinds after")
        .iter()
        .map(|k| (k["id"].as_str().expect("id"), k["open"] == true))
        .collect();
    for (id, open) in &still {
        let want_open = open_ids.iter().any(|o| o == id);
        assert_eq!(*open, want_open, "{id} after two refreshes: {out:#}");
    }
    assert_eq!(still.len(), 4, "{out:#}");
}

/// A config the shipped price table prices, one model of which sets its own
/// output price and one of which no source prices in full, so the Prices
/// kind carries a table-only line, an own-price line and a missing price.
fn prices_config() -> routectl_router::Config {
    use routectl_router::{ModelEntry, PricingConfig, ProviderEntry};
    let mut cfg = routectl_router::Config::default();
    cfg.providers.insert(
        "anth".to_string(),
        ProviderEntry::anthropic_api("env://ANTH_KEY"),
    );
    cfg.models.insert(
        "aaa-haiku".to_string(),
        ModelEntry::new("anth", "claude-haiku-5-5"),
    );
    let mut own = ModelEntry::new("anth", "claude-fable-5-2");
    own.pricing = Some(PricingConfig {
        output_per_mtok: Some(60.0),
        ..Default::default()
    });
    cfg.models.insert("fable".to_string(), own);
    let mut partial = ModelEntry::new("anth", "unlisted-model");
    partial.pricing = Some(PricingConfig {
        input_per_mtok: Some(1.5),
        ..Default::default()
    });
    cfg.models.insert("stub".to_string(), partial);
    cfg.models.insert(
        "nopriced".to_string(),
        ModelEntry::new("anth", "unlisted-model"),
    );
    cfg
}

/// The sentences `routectl doctor` writes for `prices_config`'s Prices
/// section: `price tables` among the model names (`aaa-haiku` sorts before
/// it); each priced model reads `in $.., out $..` with no `priced --`, no
/// provider, kind or upstream and no source token, an own price named by
/// its block, a missing one as `no price for .. - set in
/// [models.<m>.pricing]`, and a model with no price reads that clause
/// alone. Read from the findings, not the page: Doctor draws them as one
/// line pointing at Config.
///
/// Mutation checks: restore the old `priced -- {selector}; {fields}` form
/// in pricing_finding -> red; restore the `unpriced: no source prices it --
/// provider ..` form in unpriced_detail -> red (`nopriced`).
#[test]
fn doctor_price_sentences_read_short() {
    let findings = crate::commands::doctor::pricing_and_knob_findings(prices_config());
    let detail = |name: &str| {
        findings
            .iter()
            .find(|f| f.section == "pricing" && f.name == name)
            .map_or_else(
                || panic!("no `{name}` price check: {findings:#?}"),
                |f| f.detail.clone(),
            )
    };
    let haiku = detail("aaa-haiku");
    assert!(haiku.starts_with("in $"), "{haiku}");
    for word in [
        "priced",
        "provider",
        "kind",
        "upstream",
        "(shipped)",
        "model-config",
    ] {
        assert!(!haiku.contains(word), "`{word}` in `{haiku}`");
    }
    let fable = detail("fable");
    assert!(
        fable.contains("out $60.00") && fable.ends_with("; output from [models.fable.pricing]"),
        "{fable}"
    );
    let stub = detail("stub");
    assert!(
        stub.contains(
            "no price for output, cache read, cache write 5m, cache write 1h - set in \
                       [models.stub.pricing]"
        ),
        "{stub}"
    );
    assert_eq!(
        detail("nopriced"),
        "no price for input, output, cache read, cache write 5m, cache write 1h - set in \
         [models.nopriced.pricing]"
    );
}

/// Doctor's passed price checks are one line, not a list of price
/// sentences: "Prices: 4 models checked - See Config", the count being the
/// model checks (the `price tables` check is not a model), the link opening
/// the Config view. No price sentence is drawn anywhere on Doctor and the
/// line opens nothing. A price check that fails is still drawn as its own
/// finding, under the Prices kind, and is not counted in the line. No
/// passed sentence the page shows carries a backtick (the Output limits
/// default included).
///
/// Mutation checks: build the pricing group with doctorPassKind in
/// doctorPasses (drop the PRICES_SECTION branch) -> red (no line; the
/// sentences are drawn); count `price tables` in doctorPricesLine -> red
/// (5 models); pass every finding to doctorPasses -> red (the failing
/// check is counted in the line).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_doctor_prices_are_one_line_pointing_at_config() {
    let findings = crate::commands::doctor::pricing_and_knob_findings(prices_config());
    let models = findings
        .iter()
        .filter(|f| f.section == "pricing" && f.name != "price tables")
        .count();
    assert_eq!(models, 4, "premise: four model checks: {findings:#?}");
    let open_ids = [format!("doctor-passes-{}", id_key("knobs"))];
    let mut served = serde_json::to_value(&findings).expect("findings serialize");
    served.as_array_mut().expect("a list").push(check(
        "pricing",
        "broken-price",
        "Fail",
        "price table could not be read",
    ));
    let row = json!({ "findings": served, "open": open_ids });
    let out = doctor_scenario("doctor-pass-kinds", "doctor", Some(row));

    let line = &out["prices_line"];
    assert_eq!(
        line["text"], "Prices: 4 models checked - See Config",
        "{out:#}"
    );
    assert_eq!(line["link_view"], "config", "{out:#}");
    assert_eq!(line["is_disclosure"], false, "{out:#}");
    let passes_text = out["passes_text"].as_str().expect("passes text");
    for f in findings.iter().filter(|f| f.section == "pricing") {
        assert!(
            !passes_text.contains(&f.detail),
            "a price sentence drawn: `{}`: {out:#}",
            f.detail
        );
    }
    let prices = out["finding_kinds"]
        .as_array()
        .expect("finding kinds")
        .iter()
        .find(|k| k["title"] == "Prices")
        .unwrap_or_else(|| panic!("the failing price check is a finding: {out:#}"));
    assert_eq!(prices["names"], json!(["broken-price"]), "{out:#}");
    assert!(
        passes_text.contains("max_output_tokens"),
        "positive control: the Output limits sentence is drawn: {out:#}"
    );
    assert!(
        !passes_text.contains('`'),
        "a backtick shows: {passes_text}"
    );
}

/// The `cache markers` pass and the panel a served report carries, from the
/// section's own builders over a report of 3 ignoring, 2 clear and 1
/// insufficient lanes, or over an unreadable ledger when `unavailable`.
fn cache_markers_served(unavailable: bool) -> (Value, Value) {
    let mut report = crate::commands::doctor::sample_report(3, 2, 1, true);
    if unavailable {
        report.status = crate::cache_ignore::CacheIgnoreStatus::Unavailable("no_data");
    }
    let (finding, panel) = crate::commands::doctor::markers_finding_and_panel(&report);
    (
        serde_json::to_value(finding).expect("finding serializes"),
        serde_json::to_value(panel).expect("panel serializes"),
    )
}

fn cache_markers_scenario(finding: &Value, panel: Option<Value>) -> Value {
    let row = json!({
        "findings": [finding],
        "panel": panel.clone().unwrap_or(Value::Null),
        "drop": panel.is_none(),
        "kind_id": format!("doctor-passes-{}", id_key("cache")),
    });
    doctor_scenario("doctor-cache-markers", "doctor", Some(row))
}

/// The `cache markers` pass reads its counts from the report's panel as a
/// label and number list, never from its sentence: served counts that
/// disagree with the sentence's numbers are the ones shown, the lanes line
/// carries the window, a zero reads faint, and the truncation note shows.
///
/// Mutation checks: render the sentence for every pass (return null from
/// cacheMarkerCounts) -> red (no counts); read `clear` for the insufficient
/// row in CACHE_MARKER_ROWS -> red (values).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_doctor_cache_markers_read_their_counts_from_the_panel() {
    let (finding, real_panel) = cache_markers_served(false);
    let sentence = finding["detail"].as_str().expect("sentence").to_owned();
    assert!(
        sentence.starts_with("6 lanes evaluated") && real_panel["lanes_evaluated"] == 6,
        "premise: the sentence and panel agree on 6 lanes: {sentence} {real_panel}"
    );
    let panel = json!({
        "state": "evaluated",
        "window_hours": 12,
        "lanes_evaluated": 9,
        "ignoring": 5,
        "clear": 4,
        "insufficient": 0,
        "truncated": true,
    });

    let out = cache_markers_scenario(&finding, Some(panel));

    assert_eq!(out["entry"], true, "{out:#}");
    assert_eq!(out["detail"], Value::Null, "no sentence: {out:#}");
    assert_eq!(
        out["labels"],
        json!([
            "Lanes evaluated, last 12 h",
            "Markers sent with no cache activity",
            "With cache activity",
            "Too few turns to judge",
        ]),
        "{out:#}"
    );
    assert_eq!(out["values"], json!(["9", "5", "4", "0"]), "{out:#}");
    assert_eq!(out["zero_values"], 1, "{out:#}");
    assert_eq!(out["note"], "More lanes were not evaluated", "{out:#}");
    assert!(
        !out["text"]
            .as_str()
            .expect("text")
            .contains("evaluated over"),
        "{out:#}"
    );
}

/// Without a usable panel the `cache markers` pass reads as its sentence:
/// the panel left out (an older daemon), null, unavailable, carrying a
/// non-integer count, or with verdict counts that do not add up to the lanes.
///
/// Mutation check: drop the sum test in cacheMarkerCounts -> red (the
/// inconsistent panel draws counts).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_doctor_cache_markers_fall_back_to_the_sentence() {
    let (evaluated, good) = cache_markers_served(false);
    let (unavailable, unavailable_panel) = cache_markers_served(true);
    assert_eq!(unavailable["detail"], "unavailable: no_data", "premise");
    let with = |key: &str, value: Value| {
        let mut panel = good.clone();
        panel[key] = value;
        Some(panel)
    };
    let cases = [
        ("absent", &evaluated, None),
        ("null", &evaluated, Some(Value::Null)),
        ("unavailable", &unavailable, Some(unavailable_panel)),
        ("fractional", &evaluated, with("clear", json!(1.5))),
        (
            "inconsistent",
            &evaluated,
            with("lanes_evaluated", json!(7)),
        ),
    ];
    for (case, finding, panel) in cases {
        let out = cache_markers_scenario(finding, panel);

        assert_eq!(out["entry"], true, "{case}: {out:#}");
        assert_eq!(out["detail"], finding["detail"], "{case}: {out:#}");
        assert_eq!(out["labels"], json!([]), "{case}: {out:#}");
    }
}

/// Two lines show only when they matter. The model-problem line is left out
/// at zero (the empty Models badge already says so) and back, "N model
/// problem (N lanes) - See Models", once a lane carries a cause. The
/// capability-write counters are one line, "Capability writes: no failures
/// since start", while all are zero, and the three counters with what a
/// failure means once any is not.
///
/// Mutation checks: drop the zero test in doctorModelProblemsSection -> red
/// (a "0 model problems" line when calm); drop the `failed` test in
/// doctorCapWrites -> red (the calm state draws the counters).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_doctor_quiet_lines_show_only_when_they_matter() {
    let out = doctor_scenario("doctor-quiet-lines", "doctor", None);
    let (calm, failing) = (&out["calm"], &out["failing"]);

    assert_eq!(calm["model_line"], Value::Null, "{out:#}");
    assert_eq!(
        calm["writes_line"], "Capability writes: no failures since start",
        "{out:#}"
    );
    assert_eq!(calm["writes_counters"], 0, "{out:#}");

    assert_eq!(
        failing["model_line"], "1 model problem (1 lane) - See Models",
        "{out:#}"
    );
    assert_eq!(failing["writes_line"], Value::Null, "{out:#}");
    assert_eq!(
        failing["writes_hint"], "A learned verdict may not survive a restart",
        "{out:#}"
    );
    assert_eq!(failing["writes_counters"], 3, "{out:#}");
}
