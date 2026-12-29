// The Now view in a real headless Chrome. Needs attention: each item's
// cause, raw token and fix drawn as text, the fix a focusable code element
// whose selection survives refreshes, a recovered item grey and outside the
// counts, every cause once, target links to their view, and an attention
// failure confined to its own section. Accounts at a glance: every
// subscription account under its pool, a seat with no reading saying so,
// and meters that turn amber then red with a word. `include!`d into a child
// module of `page::tests` beside `browser`; the scenarios live in
// page_browser_now_driver.js.

use serde_json::{Value, json};

const NOW_DRIVER: &str = include_str!("page_browser_now_driver.js");

const NOW_BUDGET_MS: u64 = 40_000;

fn now_scenario(name: &'static str) -> Value {
    browser::run_scenario(&browser::Scenario {
        name,
        hash: "now",
        snippets: &[NOW_DRIVER],
        budget_ms: NOW_BUDGET_MS,
    })
    .result
}

fn fixture_attention() -> Value {
    crate::handlers::status::panel_fixtures::aggregate_json()["panels"]["attention"].clone()
}

fn fixture_items() -> Vec<Value> {
    fixture_attention()["data"]["items"]
        .as_array()
        .expect("the attention fixture lists items")
        .clone()
}

fn drawn_rows(result: &Value) -> &Vec<Value> {
    result["rows"].as_array().expect("rows observed")
}

fn str_of<'a>(value: &'a Value, what: &str) -> &'a str {
    value
        .as_str()
        .unwrap_or_else(|| panic!("{what} is text: {value:#}"))
}

/// A selection over a fix command holds across two refreshes that each
/// served a different fix for that item (positive control: the server's fix
/// moved, a sibling cause repainted), catches up once released, and the
/// code element is a focusable `<code>` the keyboard reaches.
///
/// Mutation check: drop the markRefreshUnit call on attentionItem -> red
/// (the held text is replaced by the next round's fix).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_now_a_selected_fix_command_survives_refreshes_and_takes_focus() {
    let result = now_scenario("now-fix-selection");
    let obs: Vec<&Value> = std::iter::once(&result["baseline"])
        .chain(result["rounds"].as_array().expect("rounds observed"))
        .collect();
    assert_eq!(obs.len(), 3, "{result:#}");
    let picked = str_of(&obs[0]["picked"], "the selected fix");

    assert!(!picked.is_empty(), "the scenario selected the fix");
    for (i, o) in obs.iter().enumerate() {
        for flag in ["same_text", "same_anchor", "connected"] {
            assert_eq!(o[flag], true, "`{flag}` broke at observation {i}: {o:#}");
        }
        assert_eq!(o["shown_fix"], picked, "the held fix changed at {i}: {o:#}");
    }
    for (i, o) in obs.iter().enumerate().skip(1) {
        assert_ne!(
            o["served_fix"], o["shown_fix"],
            "positive control: round {i} served another fix: {o:#}"
        );
    }
    for pair in obs.windows(2) {
        assert_ne!(
            pair[0]["figure"], pair[1]["figure"],
            "positive control: a sibling item repainted: {obs:#?}"
        );
    }
    let released = &result["released"];
    assert_eq!(
        released["shown_fix"], released["served_fix"],
        "{released:#}"
    );
    let focus = &result["focus"];
    assert_eq!(focus["tag"], "code", "{focus:#}");
    assert_eq!(focus["tab_index"], 0, "{focus:#}");
    assert_eq!(focus["focused"], true, "{focus:#}");
}

/// Ctrl+A pressed on the focused fix command selects that command alone; a
/// click selects it whole. On the focused pane, which is no command, the
/// page leaves the key alone (control: the handler acts on copyable code
/// only).
///
/// Mutation check: drop the keydown listener in initActions -> red (the
/// selection is empty).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_now_ctrl_a_on_a_focused_fix_selects_only_the_command() {
    let result = now_scenario("now-fix-select-all");
    let (fix, pane) = (&result["fix"], &result["pane"]);
    let command = str_of(&result["fix_text"], "the fix command");

    assert!(command.starts_with("routectl "), "{result:#}");
    assert_eq!(fix["focused"], true, "{result:#}");
    assert_eq!(fix["prevented"], true, "{result:#}");
    assert_eq!(fix["selection"], command, "{result:#}");
    assert_eq!(result["user_select"], "all", "{result:#}");
    assert_eq!(pane["focused"], true, "{result:#}");
    assert_eq!(pane["prevented"], false, "{result:#}");
    assert_eq!(pane["selection"], "", "{result:#}");
}

/// Every fixture item is drawn once, in the panel's order, with its subject
/// and cause as the daemon sent them; an active item also with its raw
/// token as the cause line's title, its fix and a link to its view that
/// opens it, a recovered one with none of those. Each cause appears in the
/// Now body exactly once.
///
/// Mutation check: append the cause to the head as well as the cause line
/// in attentionItem -> red (the cause appears twice).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_now_each_fixture_cause_renders_once_with_its_token_fix_and_link() {
    let items = fixture_items();
    let result = now_scenario("now-attention-list");
    let rows = drawn_rows(&result);
    let body = str_of(&result["body_text"], "the Now body text");

    assert_eq!(rows.len(), items.len(), "{result:#}");
    for (item, row) in items.iter().zip(rows) {
        let cause = str_of(&item["cause"], "a cause");
        assert_eq!(row["cause"], item["cause"], "{row:#}");
        assert_eq!(row["subject"], item["subject"], "{row:#}");
        assert_eq!(
            body.matches(cause).count(),
            1,
            "cause `{cause}` is not drawn exactly once"
        );
        if item["state"] == "recovered" {
            for part in ["raw", "fix", "href"] {
                assert!(row[part].is_null(), "a recovered `{part}`: {row:#}");
            }
            continue;
        }
        assert_eq!(row["raw"], item["raw_token"], "{row:#}");
        assert_eq!(row["fix"], item["fix"], "{row:#}");
        let target = str_of(&item["target"], "a target");
        assert_eq!(row["href"], format!("#{target}"), "{row:#}");
        assert!(
            str_of(&row["link_text"], "the link text").starts_with("See "),
            "{row:#}"
        );
    }
    let after = &result["after_click"];
    assert_eq!(after["hash"], result["clicked_href"], "{result:#}");
    assert_eq!(
        after["pane_shown"], true,
        "the link opened its view: {after:#}"
    );
    assert!(
        items.iter().any(|item| item["fix"].is_null())
            && items.iter().any(|i| i["fix"].is_string()),
        "positive control: the fixture has items with and without a fix"
    );
    assert!(
        items.iter().any(|item| item["state"] == "recovered"),
        "positive control: the fixture has a recovered item"
    );
}

/// A doctor failure's remediation is drawn as plain text under the item,
/// with no fix code element: it is an instruction in words, not a line to
/// copy. An account item beside it keeps its fix as a code element
/// (positive control).
///
/// Mutation check: draw the remediation through attentionFix in
/// attentionItem -> red (the remediation is a fix code element and no
/// remediation text is drawn).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_now_a_doctor_failure_shows_its_remediation_as_text() {
    let items = fixture_items();
    let result = now_scenario("now-attention-list");
    let rows = drawn_rows(&result);
    let (doctor, row) = items
        .iter()
        .zip(rows)
        .find(|(item, _)| item["kind"] == "doctor_failure")
        .expect("the fixture lists a doctor failure");

    let remediation = str_of(&doctor["remediation"], "the served remediation");
    assert!(doctor["fix"].is_null(), "{doctor:#}");
    assert_eq!(row["remediation"], remediation, "{row:#}");
    assert!(row["fix"].is_null(), "no fix code: {row:#}");
    assert_eq!(row["code_in_remediation"], 0, "{row:#}");
    let (fixed, fixed_row) = items
        .iter()
        .zip(rows)
        .find(|(item, _)| item["fix"].is_string())
        .expect("positive control: an item with a fix");
    assert_eq!(fixed_row["fix"], fixed["fix"], "{fixed_row:#}");
    assert!(fixed_row["remediation"].is_null(), "{fixed_row:#}");
}

/// The recovered item renders grey with "recovered N min ago" read against
/// the panel's as_of and no severity word, and the section counts are the
/// daemon's active counts: the recovered broken pool is not among them
/// although an active broken pool is.
///
/// Mutation checks: tally broken from every item in attentionSection
/// (recovered included) -> red ("2 broken"); drop the recovered cause rule
/// from dash_components.css -> red (the cause keeps the text color).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_now_a_recovered_item_is_grey_and_not_counted() {
    let counts = &fixture_attention()["data"]["counts"];
    let result = now_scenario("now-attention-list");
    let rows = drawn_rows(&result);
    let recovered: Vec<&Value> = rows
        .iter()
        .filter(|r| str_of(&r["class_name"], "a class").contains("attn-item--recovered"))
        .collect();
    let active_broken = rows
        .iter()
        .filter(|r| str_of(&r["class_name"], "a class").contains("attn-item--broken"))
        .count();

    assert_eq!(recovered.len(), 1, "{result:#}");
    let row = recovered[0];
    assert!(row["severity"].is_null(), "{row:#}");
    assert_eq!(row["recovered"], "recovered 7 min ago", "{row:#}");
    assert_eq!(row["cause_color"], result["faint"], "{row:#}");
    let active = rows
        .iter()
        .find(|r| r["recovered"].is_null())
        .expect("an active row");
    assert_eq!(
        active["cause_color"], result["fg"],
        "positive control: an active cause is not grey"
    );
    assert_eq!(active_broken, 1, "positive control: one active broken item");
    assert_eq!(counts["recovered"], 1, "the fixture recovered one item");
    let expected = vec![
        format!("{} broken", counts["broken"]),
        format!("{} degraded", counts["degraded"]),
    ];
    assert_eq!(result["counts"], Value::from(expected), "{result:#}");
}

fn forms_of(case: &Value) -> &Vec<Value> {
    case["items"].as_array().expect("items drawn")
}

/// Whether a drawn item shows or names `text` anywhere a reader meets it:
/// its shown text, its accessible name, or a code element in it.
fn item_carries(item: &Value, text: &str) -> bool {
    let codes = item["codes"].as_array().expect("codes read");
    str_of(&item["shown"], "the shown text").contains(text)
        || str_of(&item["name"], "the accessible name").contains(text)
        || codes
            .iter()
            .any(|c| c.as_str().is_some_and(|c| c.contains(text)))
}

/// The recovered item of a drawn case, checked against what was served: one
/// faint line naming its subject, its cause, then " - recovered 12 min ago"
/// set apart by a dash, in the text shown and in the accessible name, so the
/// age never reads as part of the cause; with no fix command, no raw
/// token and no card border, though the daemon sent both a fix and a token.
fn assert_recovered_line(case: &Value, item: &Value) {
    let served = case["served"]
        .as_array()
        .expect("served items")
        .iter()
        .find(|s| s["state"] == "recovered")
        .expect("a recovered item was served");
    let (fix, raw) = (
        str_of(&served["fix"], "the served fix"),
        str_of(&served["raw_token"], "the served token"),
    );
    let line = format!(
        "{} {} - recovered 12 min ago",
        str_of(&served["subject"], "the subject"),
        str_of(&served["cause"], "the cause")
    );

    assert!(
        str_of(&item["class_name"], "a class").contains("attn-item--recovered"),
        "{item:#}"
    );
    assert_eq!(item["shown"], line.as_str(), "{item:#}");
    assert_eq!(item["name"], line.as_str(), "{item:#}");
    assert!(!item_carries(item, fix), "the fix is drawn: {item:#}");
    assert!(!item_carries(item, raw), "the raw token is drawn: {item:#}");
    assert_eq!(item["codes"], json!([]), "{item:#}");
    assert_eq!(item["border_top"], "0px", "{item:#}");
    assert_eq!(item["color"], case["faint"], "{item:#}");
}

/// Nothing listed: the all-clear line alone. One recovered item alone: the
/// all-clear line, then the recovered line, in one list with no wider gap
/// than the lines' own spacing, the line at the all-clear's size. One active
/// item and one recovered: the active card with its fix, link and border,
/// then the recovered line, and no all-clear. The active card's raw token
/// is the cause line's tooltip only: neither shown nor spoken, its
/// accessible name is the subject, cause and fix in words.
///
/// The active item is a row of one card around the list; quiet lines alone
/// take no card.
///
/// Mutation checks: draw the recovered item through the active card path in
/// attentionItem -> red (fix and raw token drawn); drop the `:has` card rule
/// from `.attn-list` -> red (no card around the active row); give
/// `.attn-item` its own border again -> red; append rawTokenText to the
/// active item again -> red (the spoken name carries the token); drop the
/// cause line's title -> red (no tooltip); append `lead` to the
/// section rather than to the list in attentionSectionWith -> red (two
/// blocks); drop the `.attn-clear + .attn-item--recovered` spacing rule ->
/// red (the gap widens to the list gap); join the age to the cause with a
/// bare space in recoveredLine -> red (shown and spoken run together).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_now_attention_draws_zero_recovered_and_mixed_cases() {
    let result = now_scenario("now-attention-forms");
    let (zero, recovered, mixed) = (&result["zero"], &result["recovered"], &result["mixed"]);

    assert_eq!(zero["lines"], json!(["clear"]), "{zero:#}");
    assert_eq!(zero["clear"], "Nothing needs attention now.", "{zero:#}");
    assert_eq!(forms_of(zero).len(), 0, "{zero:#}");

    assert_eq!(recovered["lists"], 1, "one block: {recovered:#}");
    assert_eq!(
        recovered["list_border"], "0px",
        "quiet lines alone take no card: {recovered:#}"
    );
    assert_eq!(
        recovered["lines"],
        json!(["clear", "attn-item attn-item--recovered"]),
        "{recovered:#}"
    );
    let gap = recovered["gaps"][0].as_f64().expect("a gap");
    assert!(
        (0.0..=4.0).contains(&gap),
        "the lines read as one block: {gap}px apart: {recovered:#}"
    );
    let line = &forms_of(recovered)[0];
    assert_recovered_line(recovered, line);
    assert_eq!(line["font_size"], recovered["clear_font_size"], "{line:#}");

    assert!(mixed["clear"].is_null(), "{mixed:#}");
    let forms = forms_of(mixed);
    assert_eq!(forms.len(), 2, "{mixed:#}");
    let (active, quiet) = (&forms[0], &forms[1]);
    let served = &mixed["served"][0];
    assert_eq!(active["fix"], served["fix"], "{active:#}");
    let token = str_of(&served["raw_token"], "the served token");
    assert_eq!(active["raw"], token, "the tooltip: {active:#}");
    assert_eq!(active["raw_hidden"], json!([]), "{active:#}");
    let name = str_of(&active["name"], "the spoken name");
    assert!(!name.contains(token), "the token is read aloud: {active:#}");
    assert!(
        name.contains(str_of(&served["cause"], "the cause")),
        "positive control: the name carries the cause sentence: {active:#}"
    );
    assert!(
        !str_of(&active["visible"], "the visible text").contains(token),
        "the raw token is a visible line: {active:#}"
    );
    assert!(
        item_carries(active, str_of(&served["fix"], "the fix")),
        "positive control: the probe sees an active fix: {active:#}"
    );
    assert_ne!(
        mixed["list_border"], "0px",
        "the active rows sit in one card: {mixed:#}"
    );
    assert_eq!(
        active["border_left"], "0px",
        "the item is a row of the card, not a card of its own: {active:#}"
    );
    assert_recovered_line(mixed, quiet);
    assert!(
        active["height"].as_f64() > quiet["height"].as_f64(),
        "the recovered line is smaller than the card: {mixed:#}"
    );
}

/// One reading of a needs-attention head: the name its title reads as, and
/// its tally parts as `(severity, figure, text)`.
fn tally_parts(head: &Value) -> Vec<(String, String, String)> {
    head["parts"]
        .as_array()
        .expect("tally parts")
        .iter()
        .map(|p| {
            (
                str_of(&p["severity"], "a severity").to_owned(),
                str_of(&p["figure"], "a figure").to_owned(),
                str_of(&p["text"], "a part").to_owned(),
            )
        })
        .collect()
}

/// Room for four served answers, two poll rounds each.
const TALLY_BUDGET_MS: u64 = 60_000;

/// Now and Doctor head the needs-attention list one way: "Needs attention",
/// then per active severity a plain figure and its state word as its own
/// element in that state's color (never a pill), and the figure 0 alone in
/// the faint color on Doctor when nothing is active (Now says so in its
/// all-clear line instead). Every row shows its severity word only while the
/// rows hold more than one severity, or one the tally does not count (that
/// severity as the daemon wrote it). Each case is read on both views.
///
/// Mutation checks: draw the row word whatever the rows hold (`worded`
/// always true in attentionList) -> red (the one-severity case shows
/// words); never draw it -> red (the mixed case shows none); drop the
/// unknown-severity clause in rowsSayTheirSeverity -> red (the unknown case
/// shows no word); give
/// `.attn-count--degraded` its pill background again -> red; join the
/// parts as "2 broken, 1 degraded" text -> red (one part); draw Doctor's
/// head without the tally (sectionHead alone) -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_needs_attention_heads_one_way_on_now_and_doctor() {
    let out = browser::run_scenario(&browser::Scenario {
        name: "now-attention-tally",
        hash: "now",
        snippets: &[NOW_DRIVER],
        budget_ms: TALLY_BUDGET_MS,
    })
    .result;
    let transparent = "rgba(0, 0, 0, 0)";

    for view in ["now", "doctor"] {
        let one = &out["one"][view];
        let n = one["active_rows"].as_u64().expect("rows");
        assert!(n >= 2, "{view}: premise, several rows: {out:#}");
        assert_eq!(
            tally_parts(one),
            vec![(
                "degraded".to_owned(),
                n.to_string(),
                format!("{n} degraded")
            )],
            "{view}: {out:#}"
        );
        assert_eq!(one["parts"][0]["color"], out["warn"], "{view}: {out:#}");
        assert_eq!(
            one["parts"][0]["background"], transparent,
            "{view}: {out:#}"
        );
        assert_eq!(
            one["words"],
            json!([]),
            "{view}: one severity, no row word: {out:#}"
        );
        assert_eq!(
            one["name"],
            format!("Needs attention {n} degraded"),
            "{view}: {out:#}"
        );
        assert_eq!(one["title"], "Needs attention", "{view}: {out:#}");
        assert_eq!(one["tally_beside_title"], true, "{view}: {out:#}");

        let mixed = &out["mixed"][view];
        let parts = tally_parts(mixed);
        assert_eq!(parts.len(), 2, "{view}: two parts: {out:#}");
        assert_eq!(parts[0].0, "broken", "{view}: {out:#}");
        assert_eq!(parts[1].0, "degraded", "{view}: {out:#}");
        assert_eq!(mixed["parts"][0]["color"], out["neg"], "{view}: {out:#}");
        assert_eq!(mixed["parts"][1]["color"], out["warn"], "{view}: {out:#}");
        let words = mixed["words"].as_array().expect("row words");
        assert_eq!(
            words.len() as u64,
            mixed["active_rows"].as_u64().expect("rows"),
            "{view}: every row worded when severities differ: {out:#}"
        );
        assert!(words.contains(&json!("Broken")), "{view}: {out:#}");
        assert!(words.contains(&json!("Degraded")), "{view}: {out:#}");

        let unknown = &out["unknown"][view];
        let n = unknown["active_rows"].as_u64().expect("rows");
        assert!(n >= 2, "{view}: premise, several rows: {out:#}");
        assert!(
            tally_parts(unknown).iter().all(|p| p.0 == "none"),
            "{view}: premise, the tally counts none of them: {out:#}"
        );
        assert_eq!(
            unknown["words"],
            json!(vec!["critical"; usize::try_from(n).expect("a row count")]),
            "{view}: a severity the tally does not count is said per row: {out:#}"
        );
    }
    let clear = &out["clear"];
    assert_eq!(clear["now"]["parts"], json!([]), "{out:#}");
    assert_eq!(
        tally_parts(&clear["doctor"]),
        vec![("none".to_owned(), "0".to_owned(), "0".to_owned())],
        "{out:#}"
    );
    assert_eq!(
        clear["doctor"]["parts"][0]["color"], out["faint"],
        "{out:#}"
    );
}

/// The empty ledger's card on Now starts its title and text where a card's
/// content starts, as every other block does, rather than centered in the
/// card. Positive control: the card is far wider than its text column, so a
/// centered column would sit well right of the edge.
///
/// Mutation check: put back `justify-content: center` on `.empty` (with its
/// flex display) -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_now_the_empty_message_starts_at_the_left_edge() {
    use crate::handlers::status::panel_fixtures::FIXTURE_NOW_MS;
    use crate::handlers::status::ui_case_fixtures::{CaseSource, UiCase};
    let out = browser::run_case_scenario_with(
        &browser::Scenario {
            name: "now-empty-aligned",
            hash: "now",
            snippets: &[NOW_DRIVER],
            budget_ms: NOW_BUDGET_MS,
        },
        browser::CaseServed {
            source: CaseSource::open(UiCase::Empty, FIXTURE_NOW_MS, "127.0.0.1:8787"),
            now_ms: Some(FIXTURE_NOW_MS),
        },
        &["--window-size=1440,900"],
    )
    .result;

    assert_eq!(out["title"], "No requests yet", "{out:#}");
    let (card, inner) = (
        out["card_width"].as_f64().expect("a width"),
        out["inner_width"].as_f64().expect("a width"),
    );
    assert!(
        card - inner > 200.0,
        "positive control: room to center: {out:#}"
    );
    let offsets = out["offsets"].as_array().expect("offsets");
    assert_eq!(offsets.len(), 2, "{out:#}");
    for offset in offsets {
        let x = offset.as_f64().expect("an offset");
        assert!(
            x.abs() <= 0.5,
            "the text starts {x} px off the edge: {out:#}"
        );
    }
}

/// The active items read as rows of one list: every row after the first
/// divided from the one above by a hairline and none boxed on its own, and
/// one card around them all. Positive control: the fixture draws several
/// active rows.
///
/// Mutation checks: drop the divider rule
/// `.attn-item + .attn-item:not(.attn-item--recovered)` -> red; drop the
/// `:has` card rule from `.attn-list` -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_now_attention_items_are_rows_of_one_list() {
    let form = now_scenario("now-attention-rows");
    let rows: Vec<&Value> = forms_of(&form)
        .iter()
        .filter(|r| !str_of(&r["class_name"], "a class").contains("--recovered"))
        .collect();

    assert!(rows.len() >= 3, "positive control: {form:#}");
    assert_ne!(form["list_border"], "0px", "one card: {form:#}");
    for (i, row) in rows.iter().enumerate() {
        assert_eq!(row["border_left"], "0px", "row {i} is boxed: {row:#}");
        let divider = if i == 0 { "0px" } else { "1px" };
        assert_eq!(row["border_top"], divider, "row {i}: {row:#}");
    }
}

/// An item that recovers changes form on the node the list already drew it
/// in, so it neither leaves the list nor runs its entrance again, and the
/// section head above it does not move.
///
/// Mutation check: give a recovered item its own id prefix in attentionItem
/// (`row.id = id + '-r'`) -> red (a new node replaces the card).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_now_a_recovering_item_changes_form_in_place() {
    let result = now_scenario("now-attention-recovers-in-place");
    let (before, after) = (&result["before"], &result["after"]);

    assert!(
        before["form"]["fix"].is_string(),
        "positive control: {before:#}"
    );
    assert!(after["form"]["fix"].is_null(), "{after:#}");
    assert_eq!(after["same_node"], true, "{result:#}");
    assert_eq!(after["connected"], true, "{result:#}");
    assert_eq!(after["form"]["id"], before["form"]["id"], "{result:#}");
    assert_eq!(
        result["drawn_entrance"], 1,
        "positive control: the probe sees the entrance: {result:#}"
    );
    assert_eq!(after["entrance"], 0, "{result:#}");
    let moved =
        after["head_top"].as_f64().expect("a top") - before["head_top"].as_f64().expect("a top");
    assert!(
        moved.abs() < 1.0,
        "the section head moved {moved}px: {result:#}"
    );
}

/// Now stacks needs attention, then the provider cards and tiles, then the
/// accounts glance, on screen in that order from top to bottom.
///
/// Mutation check: append the glance section before the traffic section in
/// buildNow -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_now_sections_run_attention_then_traffic_then_accounts() {
    let result = now_scenario("now-section-order");

    assert_eq!(
        result["sources"],
        json!(["attention", "query_series", "accounts"]),
        "{result:#}"
    );
    assert!(result["providers_in"][1].as_u64() > Some(0), "{result:#}");
    assert!(result["kpis_in"][1].as_u64() > Some(0), "{result:#}");
    assert!(result["glance_in"][2].as_u64() > Some(0), "{result:#}");
    let tops: Vec<f64> = result["tops"]
        .as_array()
        .expect("tops")
        .iter()
        .map(|t| t.as_f64().expect("a top"))
        .collect();
    assert!(tops.windows(2).all(|w| w[0] < w[1]), "{result:#}");
}

/// Daemon strings that look like markup are drawn verbatim as text.
///
/// Mutation check: parse the value as markup in attentionText (a template
/// element's parsed content appended) -> red (the cause reads "bold & ").
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_now_attention_strings_are_drawn_as_text() {
    let result = now_scenario("now-attention-markup");

    for field in ["cause", "subject", "raw"] {
        assert_eq!(result[field], result["markup"], "{field}: {result:#}");
    }
    assert_eq!(result["b_elements"], 0, "{result:#}");
    assert_eq!(result["img_elements"], 0, "{result:#}");
}

/// An attention panel that answers unavailable shows its error card in the
/// attention section only, titled, and the traffic tiles and provider cards
/// still render.
///
/// Mutation check: build the attention section outside viewSection (call
/// attentionSection(SOURCES.attention) directly) -> red (no titled card in
/// the attention section; the whole view becomes the last-resort card).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_now_an_attention_failure_cards_its_section_and_keeps_the_tiles() {
    let result = now_scenario("now-attention-unavailable");

    assert_eq!(result["error_cards"], 1, "{result:#}");
    assert_eq!(result["cards_in_attention"], 1, "{result:#}");
    assert!(
        str_of(&result["card_text"], "the card").contains("attention_failed"),
        "{result:#}"
    );
    assert_eq!(result["attention_title"], "Needs attention", "{result:#}");
    assert_eq!(result["attention_rows"], 0, "{result:#}");
    assert!(
        result["kpis"].as_u64().unwrap_or(0) > 0,
        "the tiles render: {result:#}"
    );
    assert!(
        result["providers"].as_u64().unwrap_or(0) > 0,
        "the provider cards render: {result:#}"
    );
}

/// The arguments Now's builder hands to `stack.appendChild`, in order.
fn now_sections(body: &str) -> Vec<String> {
    body.split("stack.appendChild(")
        .skip(1)
        .map(|rest| {
            rest.split('(')
                .next()
                .unwrap_or_default()
                .trim()
                .to_string()
        })
        .collect()
}

/// Every Now section goes through viewSection; the only other node is the
/// scope reset, a control composed beside the sections.
///
/// Mutation check: append `attentionSection(SOURCES.attention)` directly in
/// buildNow -> red.
#[test]
fn every_now_section_goes_through_view_section() {
    let sections = now_sections(&function_body("buildNow"));

    assert!(
        sections.iter().filter(|s| *s == "viewSection").count() >= 2,
        "positive control: Now composes its sections: {sections:?}"
    );
    for section in &sections {
        assert!(
            section == "viewSection" || section == "scopeRecovery",
            "Now appends `{section}` outside viewSection"
        );
    }
    assert_eq!(
        now_sections("stack.appendChild(viewSection(a)); stack.appendChild(attentionSection(r));"),
        ["viewSection", "attentionSection"],
        "the scan reads each appended builder"
    );
}

/// Now registers its sources with the attention list first.
#[test]
fn now_reads_attention_accounts_the_series_query_and_config() {
    assert_eq!(
        views::view_entry("now").sources,
        ["attention", "accounts", "QUERY_SERIES_SOURCE", "config"]
    );
}

// ---- accounts at a glance ---------------------------------------------------

fn fixture_accounts() -> Vec<Value> {
    crate::handlers::status::panel_fixtures::aggregate_json()["panels"]["accounts"]["data"]
        ["accounts"]
        .as_array()
        .expect("the accounts fixture lists accounts")
        .clone()
}

/// The pools the glance should draw from `accounts`, derived the way the
/// page states it: subscription accounts only, named pools by name with
/// their members in panel order, then each pool-less account alone.
fn expected_pools(accounts: &[Value]) -> Vec<(String, Vec<String>)> {
    let mut named: std::collections::BTreeMap<String, Vec<String>> = Default::default();
    let mut solo = Vec::new();
    for row in accounts.iter().filter(|r| r["subscription"] == true) {
        let account = str_of(&row["account"], "an account").to_string();
        let pools = row["pools"].as_array().expect("a pool list");
        if pools.is_empty() {
            solo.push(("No pool".to_string(), vec![account]));
            continue;
        }
        for pool in pools {
            let name = format!("Pool {}", str_of(pool, "a pool"));
            named.entry(name).or_default().push(account.clone());
        }
    }
    named.into_iter().chain(solo).collect()
}

fn drawn_pools(result: &Value) -> Vec<(String, Vec<String>)> {
    result["pools"]
        .as_array()
        .expect("pools observed")
        .iter()
        .map(|pool| {
            let seats = pool["seats"]
                .as_array()
                .expect("seats observed")
                .iter()
                .map(|seat| str_of(&seat["account"], "a seat account").to_string())
                .collect();
            (str_of(&pool["name"], "a pool name").to_string(), seats)
        })
        .collect()
}

fn drawn_seat<'a>(result: &'a Value, account: &str) -> &'a Value {
    result["pools"]
        .as_array()
        .expect("pools observed")
        .iter()
        .flat_map(|pool| pool["seats"].as_array().expect("seats observed"))
        .find(|seat| seat["account"] == account)
        .unwrap_or_else(|| panic!("no seat for {account}: {result:#}"))
}

/// Every subscription account in the served panel is drawn under each pool
/// it dispatches in, named "provider_entry (login_label)", with its login
/// state as its dot and, for a problem state, one word (the cause is the
/// attention item's; the usable case is the no-reading test below). Codex,
/// which
/// carries no traffic in the served ledger, is there too. No API-key or
/// cloud account is drawn (positive control: the panel served some). The
/// section links to the Accounts view.
///
/// Mutation check: drop the `row.subscription !== true` filter in
/// glancePools -> red (API-key accounts appear in a pool of their own).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_now_every_subscription_account_appears_under_its_pool() {
    let accounts = fixture_accounts();
    let result = now_scenario("now-glance-as-served");
    let expected = expected_pools(&accounts);

    assert_eq!(drawn_pools(&result), expected, "{result:#}");
    assert!(
        expected
            .iter()
            .any(|(_, seats)| seats.iter().any(|s| s == "codex")),
        "positive control: the trafficless Codex login is expected"
    );
    let not_subscription: Vec<&str> = accounts
        .iter()
        .filter(|r| r["subscription"] == false)
        .map(|r| str_of(&r["account"], "an account"))
        .collect();
    assert!(
        !not_subscription.is_empty(),
        "positive control: the panel serves API-key and cloud accounts"
    );
    let drawn: Vec<String> = drawn_pools(&result)
        .into_iter()
        .flat_map(|(_, seats)| seats)
        .collect();
    for account in not_subscription {
        assert!(
            !drawn.iter().any(|a| a == account),
            "{account} is not a subscription"
        );
    }
    let seat = drawn_seat(&result, "anthropic#a");
    let served = accounts
        .iter()
        .find(|r| r["account"] == "anthropic#a")
        .expect("the seat row");
    assert_eq!(seat["name"], "claude-seat (a)", "{seat:#}");
    assert_eq!(served["credential"]["state"], "unusable", "{served:#}");
    assert_eq!(seat["login_text"], "unusable", "{seat:#}");
    assert_eq!(
        seat["login_shown"], "unusable",
        "a problem state shows its word: {seat:#}"
    );
    assert!(
        str_of(&seat["login"], "a login class").contains("glance-login--broken"),
        "no login in its pools is usable, so it reads red: {seat:#}"
    );
    let codex = drawn_seat(&result, "codex");
    assert_eq!(codex["name"], "codex", "an unlabeled login: {codex:#}");
    assert_eq!(codex["no_reading"], "reports no usage windows", "{codex:#}");
    assert_eq!(codex["bars"], 0, "{codex:#}");
    assert_eq!(result["link_href"], "#accounts", "{result:#}");
}

/// A seat the meter has never read says "no reading since restart" and draws no meter at
/// all, in a pool of its own when it is in no pool. Positive control: the
/// read seat beside it draws one bar per window. That seat is logged in, so
/// its login is the dot alone, its word spoken but not shown, while the
/// unusable seat beside it shows its word.
///
/// Mutation check (login): draw the usable word as visible text in
/// glanceLogin -> red.
///
/// Mutation check: return `glanceMeter({ used: 0, length_secs: 0 }, nowMs)`
/// in place of the no-reading line in glanceReading -> red (a bar appears
/// and the text is gone).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_now_a_seat_with_no_reading_says_so_never_a_zero_meter() {
    let result = now_scenario("now-glance-levels");
    let codex = drawn_seat(&result, "codex");
    let seat = drawn_seat(&result, "anthropic#a");

    assert_eq!(codex["no_reading"], "no reading since restart", "{codex:#}");
    assert_eq!(codex["bars"], 0, "{codex:#}");
    assert_eq!(codex["meters"], Value::Array(Vec::new()), "{codex:#}");
    assert!(
        drawn_pools(&result).contains(&("No pool".to_string(), vec!["codex".to_string()])),
        "Codex in no pool is a pool of one: {result:#}"
    );
    assert_eq!(seat["bars"], 2, "positive control: {seat:#}");
    assert_eq!(seat["no_reading"], Value::Null, "{seat:#}");
    assert_eq!(
        codex["login_shown"], "",
        "a usable login shows no word: {codex:#}"
    );
    assert_eq!(
        codex["login_text"], "logged in",
        "it is still spoken: {codex:#}"
    );
    assert!(
        str_of(&codex["login"], "a login class").contains("glance-login--usable"),
        "the dot stays: {codex:#}"
    );
    assert_eq!(seat["login_shown"], "unusable", "control: {seat:#}");
}

/// A window whose used fraction arrives null draws no meter at all, never a
/// 0% one: the glance shows the invalid-payload card in its own section, and
/// the attention list and the traffic tiles beside it still render (the
/// positive control that the page drew Now from the same answer).
///
/// Mutation check: read `used` through num0 again in glanceMeter, without
/// the shape check -> red (a `0%` meter is drawn and no card).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_now_a_glance_window_with_no_used_fraction_is_an_invalid_payload() {
    let result = now_scenario("now-glance-window-unread");

    assert_eq!(result["meters"], Value::Array(Vec::new()), "{result:#}");
    assert!(
        str_of(&result["card_text"], "the card").contains("invalid_payload"),
        "{result:#}"
    );
    assert!(
        result["attention_rows"].as_u64().unwrap_or(0) > 0,
        "the attention list renders: {result:#}"
    );
    assert!(
        result["kpis"].as_u64().unwrap_or(0) > 0,
        "the tiles render: {result:#}"
    );
}

/// A window above 90% used reads amber with "nearly used"; one at its limit
/// reads red with "at limit"; one under it is the calm meter color with no
/// word. A stale reading keeps its level color, is dimmed, and says
/// "stale" beside its age. Each meter shows its percentage and is labelled
/// from its length.
///
/// Mutation checks: drop the `.meter--near` fill rule -> red (the
/// 95% fill is the calm color); use `>=` 0.9 as the near-full line -> red
/// (the stale 90% window turns amber); replace the muted stale figure rule
/// with `.meter--stale { opacity: 0.55; }` -> red (stale text faded).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_now_glance_meters_turn_amber_then_red_with_a_word() {
    let levels = now_scenario("now-glance-levels");
    let served = now_scenario("now-glance-as-served");
    let palette = &levels["palette"];
    let raised = drawn_seat(&levels, "anthropic#a")["meters"]
        .as_array()
        .expect("meters")
        .clone();
    let calm = drawn_seat(&served, "anthropic#a")["meters"]
        .as_array()
        .expect("meters")
        .clone();

    assert_ne!(palette["meter"], palette["meter_warn"], "{palette:#}");
    assert_ne!(palette["meter_warn"], palette["meter_full"], "{palette:#}");
    assert_eq!(raised[0]["pct"], "95%", "{raised:#?}");
    assert_eq!(raised[0]["word"], "nearly used", "{raised:#?}");
    assert_eq!(raised[0]["fill"], palette["meter_warn"], "{raised:#?}");
    assert_eq!(raised[1]["pct"], "100%", "{raised:#?}");
    assert_eq!(raised[1]["word"], "at limit", "{raised:#?}");
    assert_eq!(raised[1]["fill"], palette["meter_full"], "{raised:#?}");
    assert_eq!(calm[0]["label"], "5 h", "{calm:#?}");
    assert_eq!(calm[0]["pct"], "42%", "{calm:#?}");
    assert_eq!(calm[0]["word"], Value::Null, "{calm:#?}");
    assert_eq!(calm[0]["fill"], served["palette"]["meter"], "{calm:#?}");
    assert_eq!(calm[0]["opacity"], "1", "{calm:#?}");
    let stale = &calm[1];
    assert_eq!(stale["label"], "7 days - opus", "{stale:#}");
    assert_eq!(stale["pct"], "90%", "{stale:#}");
    assert_eq!(stale["fill"], served["palette"]["meter"], "{stale:#}");
    assert!(
        str_of(&stale["age"], "an age").starts_with("Stale, "),
        "{stale:#}"
    );
    assert_eq!(
        calm[0]["age"],
        Value::Null,
        "a fresh age is not shown: {calm:#?}"
    );
    assert_eq!(stale["opacity"], "1", "stale text is not dimmed: {stale:#}");
    assert_eq!(
        stale["pct_color"], served["palette"]["muted"],
        "a stale figure takes the muted text color: {stale:#}"
    );
    assert_ne!(
        calm[0]["pct_color"], served["palette"]["muted"],
        "control: a fresh figure is not muted: {calm:#?}"
    );
    assert!(
        str_of(&stale["fill_opacity"], "an opacity")
            .parse::<f64>()
            .is_ok_and(|o| o < 1.0),
        "a stale meter's fill is dimmed: {stale:#}"
    );
    assert_eq!(calm[0]["fill_opacity"], "1", "{calm:#?}");
}

/// A refresh that moves a window's use moves the same bar to the new value,
/// with its width animated; the figure beside it follows.
///
/// Mutation check: drop the width transition from `.meter-fill` -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_now_a_glance_meter_moves_on_change() {
    let result = now_scenario("now-glance-meter-moves");
    let obs: Vec<&Value> = std::iter::once(&result["baseline"])
        .chain(result["rounds"].as_array().expect("rounds observed"))
        .collect();

    assert_eq!(obs.len(), 3, "{result:#}");
    for (i, o) in obs.iter().enumerate() {
        assert_eq!(o["same_node"], true, "observation {i}: {o:#}");
        assert_eq!(o["connected"], true, "observation {i}: {o:#}");
        assert!(
            str_of(&o["transition"], "a transition").contains("width"),
            "{o:#}"
        );
    }
    for pair in obs.windows(2) {
        assert_ne!(pair[0]["pct"], pair[1]["pct"], "{obs:#?}");
        assert_ne!(pair[0]["figure"], pair[1]["figure"], "{obs:#?}");
    }
}

/// The seat dialog and its modal plumbing are gone from the page, and the
/// Now part reads no quota from the usage panel.
///
/// Mutation check: put `roots.push(el('modal-host'));` back in initActions
/// -> red.
#[test]
fn the_seat_dialog_and_modal_plumbing_are_gone() {
    let code = strip_js_comments(&script());
    let now_part = strip_js_comments(include_str!("dash_60_tab_overview.js"));
    let markup = include_str!("dashboard.html");

    assert!(
        code.contains("accountsGlanceSection") && code.contains("viewSection("),
        "positive control: the scan reads the assembled script"
    );
    for retired in [
        "modal-host",
        "offerOverlay",
        "paintOverlay",
        "seatModal",
        "SeatModal",
        "seatIndex",
        "groupQuotaByProvider",
        "'seat-open'",
        "'seat-close'",
        "'seat-backdrop'",
    ] {
        assert!(!code.contains(retired), "`{retired}` remains in the script");
    }
    assert!(!markup.contains("modal-host"), "the markup keeps the host");
    assert!(
        now_part.contains("rec.data") && !now_part.contains("quota"),
        "the Now part reads no quota"
    );
    assert!(
        !views::view_entry("now")
            .sources
            .iter()
            .any(|s| s == "usage"),
        "Now does not read the usage panel"
    );
}

/// Now composes the glance from the accounts panel, after the attention
/// list and the traffic.
///
/// Mutation check: append the glance section before the traffic section in
/// buildNow -> red.
#[test]
fn now_draws_the_glance_from_the_accounts_panel() {
    let body = function_body("buildNow");

    assert_eq!(
        now_sections(&body)
            .iter()
            .filter(|s| *s == "viewSection")
            .count(),
        3,
        "attention, traffic, then the glance: {body}"
    );
    let attention = body
        .find("viewSection('attention'")
        .expect("the attention section");
    let glance = body
        .find("viewSection('accounts', accountsGlanceSection")
        .expect("the glance section reads the accounts panel");
    let traffic = body
        .find("viewSection(QUERY_SERIES_SOURCE")
        .expect("the traffic section");
    assert!(attention < traffic && traffic < glance, "{body}");
}

/// Each Now meter names its reset under its bar, on the browser's clock
/// (`BROWSER_TIME_ZONE`, where the fixture panel's clock is Wednesday
/// 17:30): weekday and 24-hour time within six days, the date too beyond,
/// then the span. A window not started says "not started" and no time. A
/// fresh reading's age is the meter's tooltip and spoken name, never shown;
/// a stale one shows "Stale, <age> ago".
///
/// Mutation checks: drop the reset line in usageMeter -> red; show the age
/// note for every reading in glanceMeter -> red (the fresh meter shows it);
/// leave out the sr-only reading in usageMeter -> red (the spoken name lacks
/// the age).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_now_glance_meter_shows_its_reset_and_hides_a_fresh_age() {
    let result = now_scenario("now-glance-resets");
    assert_eq!(
        result["as_of_ms"],
        crate::handlers::status::panel_fixtures::FIXTURE_NOW_MS,
        "{result:#}"
    );
    let meters = drawn_seat(&result, "anthropic#a")["meters"]
        .as_array()
        .expect("meters")
        .clone();
    let (fresh, stale) = (&meters[0], &meters[1]);

    assert_eq!(fresh["reset"], "resets Wed 21:40 (in 4 h)", "{fresh:#}");
    assert_eq!(fresh["age"], Value::Null, "{fresh:#}");
    assert!(
        !str_of(&fresh["shown"], "shown").contains("ago"),
        "{fresh:#}"
    );
    assert_eq!(fresh["title"], "read 1 min ago", "{fresh:#}");
    assert!(
        str_of(&fresh["name"], "a name").ends_with("resets Wed 21:40 (in 4 h) - read 1 min ago"),
        "{fresh:#}"
    );
    assert_eq!(
        fresh["name"], "5 h 42% resets Wed 21:40 (in 4 h) - read 1 min ago",
        "the spoken name reads the window, its share and its reset: {fresh:#}"
    );
    assert_eq!(
        stale["reset"], "resets Thu 26 Nov 17:30 (in 8 days)",
        "{stale:#}"
    );
    assert!(
        str_of(&stale["age"], "an age").starts_with("Stale, "),
        "{stale:#}"
    );
    assert!(
        str_of(&stale["shown"], "shown").contains("Stale, "),
        "{stale:#}"
    );
    let unstarted = &drawn_seat(&result, "codex")["meters"][0];
    assert_eq!(unstarted["reset"], "not started", "{unstarted:#}");
    assert!(
        !str_of(&unstarted["shown"], "shown").contains(':'),
        "no clock time on an unstarted window: {unstarted:#}"
    );
}

/// Chrome switches that pin the page's color scheme, with whether it is dark.
const LOGIN_THEMES: [(&str, bool); 2] = [
    ("--blink-settings=preferredColorScheme=0", true),
    ("--blink-settings=preferredColorScheme=1", false),
];

/// A login reads the same word and the same dot color on Now and on
/// Accounts in every state the daemon sends, alone, in a pool with a usable
/// login and in a pool with none: "failed to load" takes the color
/// "unusable" has in the same place. Now shows no word for a usable login
/// and speaks it. Control: the three places give three different colors.
///
/// Mutation checks: word `not_built` apart in glanceLogin or in
/// acctLoginWord -> red; drop `not_built` from LOGIN_WORDS -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_now_and_accounts_agree_on_every_login_state() {
    let words = [
        ("usable", "logged in"),
        ("unusable", "unusable"),
        ("parked", "parked"),
        ("not_built", "failed to load"),
    ];
    let places = [
        ("alone", None),
        ("mixed", Some("mixed")),
        ("dead", Some("dead")),
    ];
    let mut rows = Vec::new();
    for (place, pool) in places {
        for (state, _) in words {
            if place == "dead" && state == "usable" {
                continue;
            }
            let pools: Vec<&str> = pool.into_iter().collect();
            rows.push(
                json!({ "account": format!("{place}-{state}"), "state": state, "pools": pools }),
            );
        }
    }
    let set = format!("window.routectlLoginRows = {};", json!(rows));
    let snippets: &'static [&'static str] =
        Box::leak(vec![&*Box::leak(set.into_boxed_str()), NOW_DRIVER].into_boxed_slice());
    for (theme, is_dark) in LOGIN_THEMES {
        let out = browser::run_scenario_with(
            &browser::Scenario {
                name: "now-login-words",
                hash: "now",
                snippets,
                budget_ms: NOW_BUDGET_MS,
            },
            &[theme],
        )
        .result;

        assert_eq!(out["dark"], is_dark, "{out:#}");
        for row in &rows {
            let account = row["account"].as_str().expect("an account");
            let (place, state) = account.split_once('-').expect("place and state");
            let word = words.iter().find(|(s, _)| *s == state).expect("a word").1;
            let (now, accounts) = (&out["now"][account], &out["accounts"][account]);
            assert_eq!(now["word"], word, "Now, {account}: {out:#}");
            assert_eq!(accounts["word"], word, "Accounts, {account}: {out:#}");
            assert_eq!(now["dot"], accounts["dot"], "{account}: {out:#}");
            let shown = if state == "usable" { "" } else { word };
            assert_eq!(now["shown"], shown, "{account}: {out:#}");
            if state != "usable" {
                assert_eq!(
                    now["dot"],
                    out["now"][format!("{place}-unusable")]["dot"],
                    "{account}: {out:#}"
                );
            }
        }
        let dot = |account: &str| out["now"][account]["dot"].clone();
        assert_ne!(dot("alone-usable"), dot("alone-not_built"), "{out:#}");
        assert_ne!(dot("mixed-not_built"), dot("dead-not_built"), "{out:#}");
    }
}

/// A login whose reading the daemon took draws its meter; the daemon started
/// again over the same ledger, which still holds that reading, says there is
/// no reading since the restart, on Now and Accounts, shown and spoken.
///
/// Mutation check: put "no reading yet" back in NO_READING -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_now_and_accounts_say_no_reading_since_restart_over_a_recorded_one() {
    use crate::handlers::status::DaemonMeta;
    use crate::handlers::status::accounts::tests::{
        anthropic_block, land_poll, router_with, state_over,
    };
    let dir = tempfile::tempdir().expect("a temp dir");
    let db_path = dir.path().join("usage.db");
    routectl_usage::open(&db_path)
        .expect("open the ledger")
        .conn()
        .execute(
            "INSERT INTO account_readings (ts_ms, account, source, report, window_secs, \
             length_class, used, started) \
             VALUES (?1, 'anthropic#work', 'poll', 'windows', 18000, 'short', 0.42, 'yes')",
            [crate::local_time::unix_ms(time::OffsetDateTime::now_utc())],
        )
        .expect("record the reading");
    let usage = format!("[usage]\ndb_path = \"{}\"\n", db_path.display());
    let start = || {
        let seat = (
            "m",
            "seat",
            anthropic_block(),
            "oauth://anthropic#work".into(),
        );
        router_with(&[seat], &usage)
    };
    let seen = |router: routectl_router::Router| {
        let runtime = tokio::runtime::Runtime::new().expect("a runtime");
        let _guard = runtime.enter();
        let swap = std::sync::Arc::new(arc_swap::ArcSwap::from_pointee(router));
        let state = state_over(swap, DaemonMeta::for_test());
        let scenario = browser::Scenario {
            name: "now-reading-words",
            hash: "now",
            snippets: &[NOW_DRIVER],
            budget_ms: NOW_BUDGET_MS,
        };
        browser::run_live_scenario(&scenario, state, async {})
            .0
            .result
    };

    let before = start();
    land_poll(&before, "anthropic#work", 42);
    let (before, after) = (seen(before), seen(start()));

    for view in ["now", "accounts"] {
        assert_eq!(before[view]["meters"], 1, "control, {view}: {before:#}");
        assert_eq!(after[view]["meters"], 0, "{view}: {after:#}");
        for form in ["shown", "spoken"] {
            let words = str_of(&after[view][form], form);
            assert!(
                words.contains("no reading since restart"),
                "{view}: {after:#}"
            );
            let words = str_of(&before[view][form], form);
            assert!(!words.contains("no reading"), "control, {view}: {before:#}");
        }
    }
}
