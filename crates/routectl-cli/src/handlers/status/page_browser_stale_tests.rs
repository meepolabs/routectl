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

    for state in ["busy", "unreachable", "malformed"] {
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
