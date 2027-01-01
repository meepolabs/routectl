// What the page says while a read is out or failed, in a real headless
// Chrome: kept figures carry their words in their own head, nothing moves,
// and no sentence claims more than the page has read. `include!`d into a
// child module of `page::tests`; the scenarios live in
// page_browser_stale_driver.js.

use serde_json::Value;

const STALE_DRIVER: &str = include_str!("page_browser_stale_driver.js");

/// Page time, not wall time: covers the busy limit and the backoff steps.
const STALE_BUDGET_MS: u64 = 400_000;

const DARK: &str = "--blink-settings=preferredColorScheme=0";
const LIGHT: &str = "--blink-settings=preferredColorScheme=1";

const STALE_WORDS: &str = "Stale: last success at ";

fn stale_scenario(name: &'static str, hash: &'static str, scheme: &str) -> Value {
    browser::run_scenario_with(
        &browser::Scenario {
            name,
            hash,
            snippets: &[STALE_DRIVER],
            budget_ms: STALE_BUDGET_MS,
        },
        &[scheme],
    )
    .result
}

fn said(reading: &Value) -> usize {
    reading["said"].as_array().expect("the stale words").len()
}

fn hint(reading: &Value) -> &str {
    reading["hint"].as_str().unwrap_or("")
}

fn ratio(value: &Value) -> f64 {
    value
        .as_f64()
        .unwrap_or_else(|| panic!("a contrast: {value:#}"))
}

/// Figures kept after a usage query failed, however it failed, say so once,
/// in the head of their own section, where its hint stands otherwise. The
/// words are drawn at 4.5:1 or more and are not hidden from a screen reader,
/// while every block of figures is dimmed once. The next good answer puts the
/// hint back.
///
/// Mutation checks: drop the sayStale call in viewSection -> red; drop the
/// `.section--stale:has(.stale-note)` rule -> red (the words are too faint);
/// drop the rule after it -> red (the figures are not dimmed).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_kept_figures_say_they_are_stale_in_their_own_head() {
    for (name, view, scheme) in [
        ("stale-busy-now", "now", DARK),
        ("stale-busy-now", "now", LIGHT),
        ("stale-overloaded-now", "now", DARK),
        ("stale-unreachable-now", "now", DARK),
        ("stale-busy-traffic", "traffic", DARK),
        ("stale-busy-traffic", "traffic", LIGHT),
        ("stale-overloaded-traffic", "traffic", DARK),
        ("stale-unreachable-traffic", "traffic", DARK),
    ] {
        let out = stale_scenario(name, view, scheme);
        let (before, during, after) = (&out["before"], &out["during"], &out["after"]);

        assert_eq!(said(before), 0, "{name}: {out:#}");
        assert_eq!(during["stale"], true, "{name}: {out:#}");
        assert!(hint(during).starts_with(STALE_WORDS), "{name}: {out:#}");
        assert_eq!(said(during), 1, "{name}: said once: {out:#}");
        assert_eq!(during["hint_hidden"], false, "{name}: {out:#}");
        assert!(
            ratio(&during["hint_contrast"]) >= 4.5,
            "{name} {scheme}: {during:#}"
        );
        for (was, is) in before["figure_opacity"]
            .as_array()
            .expect("opacities")
            .iter()
            .zip(during["figure_opacity"].as_array().expect("opacities"))
        {
            assert_eq!(was, 1, "{name}: {out:#}");
            assert!((ratio(is) - 0.45).abs() < 0.001, "{name}: {out:#}");
        }
        assert_eq!(after["hint"], before["hint"], "{name}: {out:#}");
        assert_eq!(said(after), 0, "{name}: {out:#}");
    }
}

/// A stale spell moves nothing: the Group by buttons, the table, the provider
/// cards, the tiles and the section under them stand where they stood, before,
/// during and after it.
///
/// Mutation check: drop the query-source test in renderSectionStatus -> red
/// (a line above Traffic's buttons pushes them down).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_a_stale_spell_moves_nothing() {
    for (name, view) in [
        ("stale-busy-now", "now"),
        ("stale-unreachable-now", "now"),
        ("stale-busy-traffic", "traffic"),
        ("stale-unreachable-traffic", "traffic"),
    ] {
        let out = stale_scenario(name, view, DARK);
        let before = out["before"]["places"].as_object().expect("places");

        assert_eq!(out["during"]["stale"], true, "{name}: {out:#}");
        assert!(
            before.values().all(Value::is_object),
            "{name}: every part is on the page: {out:#}"
        );
        for when in ["during", "after"] {
            assert_eq!(
                out[when]["places"], out["before"]["places"],
                "{name}, {when}: {out:#}"
            );
        }
    }
}

/// When Traffic's figures go too, its section's card says what happened and
/// when the last good read was, and the Group by buttons still stand where
/// they stood.
///
/// Mutation check: keep the `dead` or the `invalid_payload` line of a query
/// source in renderSectionStatus -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_a_read_that_loses_its_figures_leaves_the_controls_in_place() {
    let out = stale_scenario("stale-past-the-figures", "traffic", DARK);

    assert_eq!(
        out["unreadable"]["card_ink"], out["red"],
        "a failed read is red: {out:#}"
    );
    for state in ["unreadable", "unreachable", "malformed"] {
        for button in ["#usage-groupby-kmodel", "#usage-groupby-kprovider"] {
            assert_eq!(
                out[state]["places"][button], out["before"]["places"][button],
                "{state}: {out:#}"
            );
        }
        assert_eq!(out[state]["status"], "", "{state}: {out:#}");
    }
    let card = out["unreachable"]["card"].as_str().expect("a card");
    assert!(card.contains(" - last good read "), "{card}");
}

const BUSY_MESSAGE: &str = "The usage database is still busy; retrying";

/// The busy message in `reading`, checked for what holds wherever it stands:
/// one of it, amber, at full strength and 4.5:1 or more, under its head, with
/// the code as its tooltip.
fn busy_message<'a>(reading: &'a Value, label: &str) -> &'a str {
    let message = &reading["message"];
    assert_eq!(message["count"], 1, "{label}: {reading:#}");
    assert_eq!(message["ink"], message["amber"], "{label}: {reading:#}");
    assert!(ratio(&message["contrast"]) >= 4.5, "{label}: {reading:#}");
    assert_eq!(message["opacity"], 1, "{label}: {reading:#}");
    assert_eq!(message["under_head"], true, "{label}: {reading:#}");
    assert_eq!(message["title"], "db_busy", "{label}: {reading:#}");
    message["text"].as_str().expect("the message's words")
}

/// A database still busy past the limit puts one amber message between the
/// section's head and its dimmed figures, in both themes. The head keeps its
/// words, which are the only place the time is said, and nothing above the
/// message moves; the figures are the same nodes, lower by the message, and
/// come back up when it goes. A lost connection takes the message away and
/// leaves the figures, and a busy database brings it back.
///
/// Mutation checks: paint `.busy-msg` in the error colors -> red; drop it from
/// the `:has` rules -> red (the message is dimmed); keep the code in
/// markSourceTransport -> red (the message stays over a lost connection); put
/// the message before the head -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_a_busy_message_stands_over_the_kept_figures() {
    for (view, scheme) in [
        ("now", DARK),
        ("now", LIGHT),
        ("traffic", DARK),
        ("traffic", LIGHT),
    ] {
        let name: &'static str = if view == "now" {
            "stale-message-now"
        } else {
            "stale-message-traffic"
        };
        let out = stale_scenario(name, view, scheme);
        let label = format!("{name} {scheme}");

        for state in ["message", "again"] {
            let shown = &out[state];
            assert_eq!(busy_message(shown, &label), BUSY_MESSAGE, "{label}");
            assert_eq!(shown["message"]["over_figures"], true, "{label}: {out:#}");
            assert_eq!(shown["hint"], out["stale"]["hint"], "{label}: {out:#}");
            assert_eq!(said(shown), 1, "{label}: {out:#}");
            assert!(
                shown["figure_opacity"]
                    .as_array()
                    .expect("opacities")
                    .iter()
                    .all(|o| (ratio(o) - 0.45).abs() < 0.001),
                "{label}: {out:#}"
            );
        }
        assert_eq!(out["unreachable"]["message"], Value::Null, "{label}");
        assert_eq!(out["unreachable"]["card"], Value::Null, "{label}");
        assert_eq!(out["unreachable"]["stale"], true, "{label}: {out:#}");
        for state in ["stale", "message", "unreachable", "again", "after"] {
            assert_eq!(out[state]["same_figures"], true, "{label}: {state}");
        }
        for state in ["stale", "unreachable", "after"] {
            assert_eq!(
                out[state]["places"], out["before"]["places"],
                "{label}, {state}: {out:#}"
            );
        }
        if view == "traffic" {
            for button in ["#usage-groupby-kmodel", "#usage-groupby-kprovider"] {
                assert_eq!(
                    out["message"]["places"][button], out["before"]["places"][button],
                    "{label}: {out:#}"
                );
            }
        }
    }
}

/// With no figures the same amber message stands alone under the head. It
/// says when the last good read was if there has been one.
///
/// Mutation check: drop lastGoodReadText from busyMessage -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_a_busy_message_without_figures_says_the_last_good_read() {
    for (name, view, scheme) in [
        ("stale-message-alone-now", "now", DARK),
        ("stale-message-alone-traffic", "traffic", LIGHT),
    ] {
        let out = stale_scenario(name, view, scheme);

        assert_eq!(busy_message(&out["never_read"], name), BUSY_MESSAGE);
        let after_a_read = busy_message(&out["read_before"], name);
        assert!(
            after_a_read.starts_with(&format!("{BUSY_MESSAGE} - last good read ")),
            "{name}: {after_a_read}"
        );
        for state in ["never_read", "read_before"] {
            let figures = out[state]["figure_opacity"].as_array().expect("figures");
            assert!(figures.iter().all(Value::is_null), "{name}: {out:#}");
        }
    }
}

/// Leaving the view ends the busy reason: on return the kept figures are
/// stale without the message, and a section with none is loading again.
///
/// Mutation check: drop the endBusyReason call in queryInputChanged -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_a_busy_message_does_not_outlive_its_view() {
    let out = stale_scenario("stale-message-left", "traffic", DARK);
    let (kept, none) = (&out["with_figures"], &out["without_figures"]);

    assert_eq!(kept["message"], Value::Null, "{out:#}");
    assert_eq!(kept["stale"], true, "{out:#}");
    assert!(hint(kept).starts_with(STALE_WORDS), "{out:#}");
    assert_eq!(none["message"], Value::Null, "{out:#}");
    assert_eq!(none["loading"], true, "{out:#}");
}

fn traffic_rows(reading: &Value) -> &[Value] {
    let rows = reading["rows"].as_array().expect("account rows");
    assert!(!rows.is_empty(), "{reading:#}");
    rows
}

/// Accounts keeps its traffic figures when their query fails, past the busy
/// limit too, and each greyed cell's tooltip says since when they are kept;
/// hidden text says it once a row. Nothing moves, a cost that leaves something
/// out keeps its own tooltip inside the cell, and a good answer takes all of
/// it away.
///
/// Mutation checks: drop the figures in setBusyOverFigures -> red; drop the
/// cell's title, or its hidden text -> red; add the hidden text to both
/// cells -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_greyed_account_traffic_says_since_when() {
    let out = stale_scenario("stale-accounts", "accounts", DARK);
    let before = traffic_rows(&out["before"]);

    assert!(
        before
            .iter()
            .any(|r| r["titles"].as_array().map(Vec::len) == Some(1))
            && before
                .iter()
                .any(|r| r["titles"].as_array().map(Vec::len) == Some(2)),
        "premise: an account with traffic and one without: {out:#}"
    );
    assert!(
        before
            .iter()
            .any(|r| r["inner_titles"].as_array().is_some_and(|t| !t.is_empty())),
        "premise: a cost that leaves something out: {out:#}"
    );
    for state in ["busy", "overloaded"] {
        let rows = traffic_rows(&out[state]);
        assert_eq!(rows.len(), before.len(), "{state}: {out:#}");
        for (row, was) in rows.iter().zip(before) {
            if state == "busy" {
                assert_eq!(row["shown"], was["shown"], "{state}: {out:#}");
            }
            assert_eq!(row["box"], was["box"], "{state}: {out:#}");
            assert_eq!(row["inner_titles"], was["inner_titles"], "{state}");
            let titles = row["titles"].as_array().expect("titles");
            for (title, greyed) in titles.iter().zip(row["greyed"].as_array().expect("marks")) {
                assert_eq!(greyed, true, "{state}: {out:#}");
                assert!(
                    title.as_str().is_some_and(|t| t.starts_with(STALE_WORDS)),
                    "{state}: {row:#}"
                );
            }
            let hidden = row["hidden"].as_array().expect("hidden words");
            assert_eq!(hidden.len(), 1, "{state}: once a row: {row:#}");
            assert_eq!(
                hidden[0].as_str().map(|h| h.trim_start_matches(" - ")),
                titles[0].as_str(),
                "{state}: {row:#}"
            );
        }
        assert_eq!(out[state]["messages"], 0, "{state}: {out:#}");
    }
    for state in ["before", "after"] {
        for row in traffic_rows(&out[state]) {
            assert_eq!(row["hidden"], serde_json::json!([]), "{state}: {row:#}");
            for title in row["titles"].as_array().expect("titles") {
                assert_eq!(title, "", "{state}: {row:#}");
            }
        }
    }
}

/// When nothing answers, Accounts' status line says since when, so the
/// cells' hidden text does not say it again; their tooltips still do.
///
/// Mutation check: drop `isStaleSaid` from acctTrafficCells -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_an_outage_is_spoken_once_on_accounts() {
    let out = stale_scenario("stale-accounts-outage", "accounts", DARK);

    let line = out["status"].as_str().expect("the status line");
    assert!(line.starts_with(STALE_WORDS), "{out:#}");
    for row in traffic_rows(&out) {
        assert_eq!(row["hidden"], serde_json::json!([]), "{row:#}");
        assert!(
            row["titles"][0]
                .as_str()
                .is_some_and(|t| t.starts_with(STALE_WORDS)),
            "{row:#}"
        );
    }
}

/// Models keeps its unused models folded through a busy spell of any length,
/// without a message.
///
/// Mutation check: drop the figures in setBusyOverFigures -> red (they unfold).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_a_busy_database_leaves_the_unused_models_folded() {
    let out = browser::run_scenario(&browser::Scenario {
        name: "stale-models",
        hash: "models",
        snippets: &[
            "window.routectlModels = { fleet: true };",
            include_str!("page_browser_models_driver.js"),
            STALE_DRIVER,
        ],
        budget_ms: STALE_BUDGET_MS,
    })
    .result;

    assert!(out["before"].is_string(), "{out:#}");
    assert_eq!(out["busy"], out["before"], "{out:#}");
    assert_eq!(out["messages"], 0, "{out:#}");
    assert!(
        out["query_answers"].as_u64().is_some_and(|n| n > 15),
        "positive control: the read was busy past the limit: {out:#}"
    );
}

/// When nothing answers, one line per view says since when: Now's status line,
/// which then stands for the figures under it too, and the head of Traffic's
/// section.
///
/// Mutation check: return false from saidOnStatusLine -> red (Now says it
/// twice).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_an_outage_is_said_once_per_view() {
    let now = stale_scenario("stale-outage-now", "now", DARK);
    let traffic = stale_scenario("stale-outage-traffic", "traffic", DARK);

    for view in [&now, &traffic] {
        assert_eq!(view["stale"], true, "{view:#}");
        assert_eq!(said(view), 1, "{view:#}");
    }
    let line = now["status"].as_str().expect("the status line");
    assert!(line.starts_with(STALE_WORDS), "{now:#}");
    assert_eq!(hint(&now), "Click to scope", "{now:#}");
    assert!(hint(&traffic).starts_with(STALE_WORDS), "{traffic:#}");
}

/// Figures that were already minutes old when the daemon went away carry
/// their own time beside the status line's.
///
/// Mutation check: drop the time comparison in saidOnStatusLine -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_figures_older_than_the_outage_say_their_own_time() {
    let out = stale_scenario("stale-older-than-the-outage", "now", DARK);

    assert_eq!(said(&out), 2, "{out:#}");
    assert!(hint(&out).starts_with(STALE_WORDS), "{out:#}");
    assert_ne!(out["hint"], out["status"], "{out:#}");
}

/// After a long busy spell the two last good reads lie further apart than one
/// outage explains. Words that still read exactly like the line above the view
/// are left out, on Now's head and in Accounts' hidden text; a different time
/// is said.
///
/// Mutation check: drop the comparison of the words in saidOnStatusLine ->
/// red (the same words twice).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_the_same_stale_words_stand_once_per_view() {
    let now = stale_scenario("stale-one-minute-now", "now", DARK);
    assert_eq!(now["stale"], true, "{now:#}");
    assert_eq!(said(&now), 1, "{now:#}");
    assert_eq!(hint(&now), "Click to scope", "{now:#}");

    let now = stale_scenario("stale-two-minute-now", "now", DARK);
    assert_eq!(said(&now), 2, "{now:#}");
    assert_ne!(now["hint"], now["status"], "{now:#}");

    for (name, hidden_words) in [
        ("stale-one-minute-accounts", 0),
        ("stale-two-minute-accounts", 1),
    ] {
        let out = stale_scenario(name, "accounts", DARK);
        let line = out["status"].as_str().expect("the status line");
        assert!(line.starts_with(STALE_WORDS), "{name}: {out:#}");
        for row in traffic_rows(&out) {
            let hidden = row["hidden"].as_array().expect("hidden words");
            assert_eq!(hidden.len(), hidden_words, "{name}: {row:#}");
            let title = row["titles"][0].as_str().expect("a tooltip");
            assert_eq!(title == line, hidden_words == 0, "{name}: {out:#}");
        }
    }
}

/// A provider picked while the database is busy gets its title and its way
/// back at once, and no word on its data until the read has ended without
/// any; an answer with data takes the strip away.
///
/// Mutation check: pass the sentence whatever the source's state in
/// scopeRecovery -> red; leave the sentence before the button -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_a_scope_claims_no_missing_data_while_its_read_is_out() {
    let out = stale_scenario("stale-scope-waits", "now", DARK);

    for state in ["picked", "waiting", "ended"] {
        let strip = &out[state];
        let title = strip["title"].as_str().expect("the strip's title");
        assert!(title.starts_with("Scoped to "), "{state}: {out:#}");
        assert_eq!(strip["reset"], "All providers", "{state}: {out:#}");
        assert_eq!(
            strip["reset_left"], out["picked"]["reset_left"],
            "{state}: the button moved: {out:#}"
        );
    }
    for state in ["picked", "waiting"] {
        assert_eq!(out[state]["loading"], true, "{state}: {out:#}");
        assert_eq!(out[state]["hint"], Value::Null, "{state}: {out:#}");
    }
    assert_eq!(out["ended"]["hint"], "No data for this scope", "{out:#}");
    assert_eq!(out["answered"], Value::Null, "{out:#}");
}

/// The technical code under a failed read's sentence is drawn at 4.5:1 or
/// more in both themes, in the report card and outside it.
///
/// Mutation check: give `.unavailable-code` an opacity of 0.85 -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_a_failed_reads_code_is_readable() {
    for scheme in [DARK, LIGHT] {
        let out = stale_scenario("stale-code-lines", "doctor", scheme);
        let lines = out.as_array().expect("code lines");

        for in_card in [true, false] {
            assert!(
                lines.iter().any(|l| l["in_card"] == in_card),
                "{scheme}: {out:#}"
            );
        }
        for line in lines {
            assert_eq!(line["text"], "read_failed", "{scheme}: {out:#}");
            assert!(ratio(&line["contrast"]) >= 4.5, "{scheme}: {out:#}");
        }
    }
}
