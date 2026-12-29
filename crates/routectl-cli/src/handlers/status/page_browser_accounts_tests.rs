// The Accounts view in a real headless Chrome: one row per configured
// account under each pool that dispatches on it, the login state with the
// daemon's cause and a focusable fix (or a correction in plain words),
// every window labelled from its length with room, reset, age, source and
// stale or kept mark, each seat's placement rank and reason, the traffic
// over the selected range, the poll state, and the two background drivers. `include!`d into a child module of
// `page::tests`; the scenarios live in page_browser_accounts_driver.js.

use serde_json::{Value, json};

const ACCOUNTS_DRIVER: &str = include_str!("page_browser_accounts_driver.js");

const ACCOUNTS_BUDGET_MS: u64 = 30_000;

fn accounts_scenario(name: &'static str) -> Value {
    accounts_scenario_at(name, "accounts").result
}

fn accounts_scenario_at(name: &'static str, hash: &'static str) -> browser::DriverReport {
    browser::run_scenario(&browser::Scenario {
        name,
        hash,
        snippets: &[ACCOUNTS_DRIVER],
        budget_ms: ACCOUNTS_BUDGET_MS,
    })
}

fn text<'a>(value: &'a Value, what: &str) -> &'a str {
    value
        .as_str()
        .unwrap_or_else(|| panic!("{what} is text: {value:#}"))
}

/// The fixture's served row for `account`.
fn fixture_row(account: &str) -> Value {
    let panel = crate::handlers::status::accounts::fixture::populated_accounts();
    panel["data"]["accounts"]
        .as_array()
        .expect("the fixture lists accounts")
        .iter()
        .find(|row| row["account"] == account)
        .unwrap_or_else(|| panic!("the fixture has no `{account}` row"))
        .clone()
}

/// The fixture's rows grouped as the page groups them: each pool sorted,
/// with its usable count from the health fixture, then the rows in no pool,
/// whose head says they have no usage windows. A seat in two pools is a row
/// in each; the names read "provider_entry (login_label)".
///
/// Mutation check: name a row by `row.provider_entry` alone in acctHead ->
/// red (the labeled seat reads `claude-seat`).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_accounts_lists_every_credential_by_pool() {
    let out = accounts_scenario("accounts-rows");

    assert_eq!(out["error_cards"], 0, "{out:#}");
    assert_eq!(
        out["pools"],
        serde_json::json!(["backup", "seats", "Not in a pool"]),
        "{out:#}"
    );
    assert_eq!(
        out["pool_hints"],
        serde_json::json!(["1 of 2 usable", "1 of 3 usable", "No usage windows"]),
        "{out:#}"
    );
    assert_eq!(
        out["names"],
        serde_json::json!([
            "claude-seat (a)",
            "claude-seat (a)",
            "codex",
            "anthropic",
            "bed",
            "compat"
        ]),
        "{out:#}"
    );
    assert_eq!(out["seat_in_both_pools"], true, "{out:#}");
    assert_eq!(
        out["pools_hint"], "Listed under each of its pools",
        "a seat in two pools says why it shows twice: {out:#}"
    );
}

/// A logged-out seat says so in plain words with the daemon's cause, and its
/// fix is the daemon's command in a focusable code element; a parked login
/// shows the daemon's park cause, and a cloud entry that was not loaded says
/// so and where the reason is, rather than nothing.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_accounts_row_shows_the_login_cause_and_a_focusable_fix() {
    let seat = fixture_row("anthropic#a");
    let codex = fixture_row("codex");

    let out = accounts_scenario("accounts-rows");

    assert_eq!(out["seat_login"], "unusable", "{out:#}");
    let cause = text(&out["seat_cause"], "the seat cause");
    assert!(
        cause.starts_with(text(&seat["credential"]["cause"], "the served cause")),
        "{out:#}"
    );
    assert!(cause.contains(" - since "), "{out:#}");
    assert_eq!(out["seat_fix"]["tag"], "code", "{out:#}");
    assert_eq!(out["seat_fix"]["tab_index"], 0, "{out:#}");
    assert_eq!(
        out["seat_fix"]["text"], seat["credential"]["fix"],
        "{out:#}"
    );
    assert_eq!(out["codex_login"], "parked", "{out:#}");
    assert_eq!(out["codex_cause"], codex["credential"]["cause"], "{out:#}");
    assert_eq!(out["api_key_login"], "usable", "{out:#}");
    assert_eq!(
        out["cloud_cause"], "not loaded at the last start or reload; routectl's log says why",
        "{out:#}"
    );
}

/// A login that is not usable reads red when no login in its pool is usable
/// (the fixture seat: logged out, its pool siblings parked or absent), and
/// amber when it is in no pool (the unreadable compat key); a usable login
/// reads green.
///
/// Mutation check: return `blocked` for every unusable login in loginKind
/// -> red (the seat is amber).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_accounts_an_unusable_login_is_red_only_when_its_pool_has_none() {
    let out = accounts_scenario("accounts-rows");

    let class = |key: &str| {
        text(&out[key], key)
            .split(' ')
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    assert!(
        class("seat_login_class").contains(&"acct-login--broken".to_owned()),
        "{out:#}"
    );
    assert!(
        class("seat_row_class").contains(&"acct-seat--broken".to_owned()),
        "{out:#}"
    );
    assert!(
        class("compat_login_class").contains(&"acct-login--blocked".to_owned()),
        "{out:#}"
    );
    assert!(
        class("api_key_login_class").contains(&"acct-login--usable".to_owned()),
        "{out:#}"
    );
}

/// Ctrl+A pressed on the logged-out seat's focused fix command selects the
/// served command alone, and a click selects it whole; on the focused pane
/// the page leaves the key alone (control).
///
/// Mutation check: drop the keydown listener in initActions -> red (the
/// selection is empty).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_accounts_ctrl_a_on_a_focused_fix_selects_only_the_command() {
    let seat = fixture_row("anthropic#a");

    let out = accounts_scenario("accounts-fix-select-all");

    assert_eq!(out["fix_text"], seat["credential"]["fix"], "{out:#}");
    assert_eq!(out["fix"]["focused"], true, "{out:#}");
    assert_eq!(out["fix"]["prevented"], true, "{out:#}");
    assert_eq!(
        out["fix"]["selection"], seat["credential"]["fix"],
        "{out:#}"
    );
    assert_eq!(out["user_select"], "all", "{out:#}");
    assert_eq!(out["pane"]["focused"], true, "{out:#}");
    assert_eq!(out["pane"]["prevented"], false, "{out:#}");
    assert_eq!(out["pane"]["selection"], "", "{out:#}");
}

/// An unusable API-key row, which no single command readmits, shows the
/// daemon's correction as plain text and no fix code element; the
/// logged-out seat beside it keeps its login command as fix code and draws
/// no remediation (positive control).
///
/// Mutation check: draw `cred.remediation` through acctFix in acctRow ->
/// red (the key row has a fix code element and no remediation text).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_accounts_a_correction_is_plain_text_not_a_fix_command() {
    let compat = fixture_row("#compat");
    let seat = fixture_row("anthropic#a");

    let out = accounts_scenario("accounts-rows");

    assert_eq!(compat["credential"]["state"], "unusable", "{compat:#}");
    assert!(compat["credential"]["fix"].is_null(), "{compat:#}");
    let remediation = text(
        &compat["credential"]["remediation"],
        "the served remediation",
    );
    assert_eq!(out["compat_remediation"], remediation, "{out:#}");
    assert_eq!(out["compat_fix_codes"], 0, "{out:#}");
    assert_eq!(out["compat_codes"], 0, "{out:#}");
    assert!(seat["credential"]["remediation"].is_null(), "{seat:#}");
    assert_eq!(out["seat_fix"]["tag"], "code", "{out:#}");
    assert_eq!(
        out["seat_fix"]["text"], seat["credential"]["fix"],
        "{out:#}"
    );
    assert!(out["seat_remediation"].is_null(), "{out:#}");
}

/// The accounts in no pool, every one an API-key or cloud entry with no
/// usage windows, say "no usage windows" once, as the head of their table,
/// and each draws a dash in every window column spoken as those words; no
/// row repeats them. Moved out of its pool, a subscription login whose
/// reading carried no windows keeps its own words on its row
/// ("last reading had no usage windows"), and the head still speaks for the
/// others. Positive control: the table has the pool tables' window
/// columns, so there is a cell per column to hold a dash.
///
/// Mutation checks: pass `false` for the head in acctLooseGroup (never say
/// it in the head) -> red (no hint; every row repeats the words); drop the
/// `reason === ACCT_NO_WINDOWS` test in acctWindowCells -> red (Codex
/// loses its words to dashes); drop the `subscription` test in
/// acctNoWindowText -> red (Codex reads as an API-key row).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_accounts_not_in_a_pool_says_no_usage_windows_once() {
    let out = accounts_scenario("accounts-loose");

    assert_eq!(out["hint"], "No usage windows", "{out:#}");
    let windows = out["heads"]
        .as_array()
        .expect("heads")
        .iter()
        .filter(|h| {
            h.as_str()
                .is_some_and(|h| h.ends_with(" used") || h.contains(" used - "))
        })
        .count();
    assert!(windows >= 2, "positive control: window columns: {out:#}");
    let rows = out["rows"].as_array().expect("rows");
    assert_eq!(rows.len(), 3, "{out:#}");
    for row in rows {
        assert!(row["words"].is_null(), "a row repeats the words: {row:#}");
        let cells = row["cells"].as_array().expect("cells");
        assert_eq!(cells.len(), windows, "a cell per window column: {row:#}");
        for cell in cells {
            assert_eq!(cell["shown"], "-", "{row:#}");
            assert_eq!(cell["spoken"], "no usage windows", "{row:#}");
        }
    }

    let set: &'static str = "window.routectlCodexLoose = true;";
    let with_codex = browser::run_scenario(&browser::Scenario {
        name: "accounts-loose",
        hash: "accounts",
        snippets: Box::leak(vec![set, ACCOUNTS_DRIVER].into_boxed_slice()),
        budget_ms: ACCOUNTS_BUDGET_MS,
    })
    .result;
    assert_eq!(with_codex["hint"], "No usage windows", "{with_codex:#}");
    let codex = with_codex["rows"]
        .as_array()
        .expect("rows")
        .iter()
        .find(|r| r["name"] == "codex")
        .unwrap_or_else(|| panic!("codex is in no pool: {with_codex:#}"));
    assert_eq!(
        codex["words"], "last reading had no usage windows",
        "{with_codex:#}"
    );
    let dashed = with_codex["rows"]
        .as_array()
        .expect("rows")
        .iter()
        .filter(|r| r["words"].is_null())
        .count();
    assert_eq!(
        dashed, 3,
        "the API-key and cloud rows keep their dashes: {with_codex:#}"
    );
}

/// The poll line: a polled seat names its last result and its failing run,
/// `off` reads "usage poll off", and a token this build does not know is
/// shown as sent, both in one neutral color. An API-key row the poll does
/// not read draws no poll line: its row already says it has no usage
/// windows.
///
/// Mutation check: put `not_polled` back in ACCT_POLL_WORDS and drop the
/// ACCT_POLL_UNREAD return -> red (the API-key row draws a line).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_accounts_poll_state_reads_neutrally_for_every_token() {
    let out = accounts_scenario("accounts-rows");

    let seat_poll = text(&out["seat_poll"], "the seat poll line");
    assert!(
        seat_poll.starts_with("usage poll failed (timed out) 1 min ago - failing for 2 min"),
        "{out:#}"
    );
    assert_eq!(out["compat_poll"], "usage poll off", "{out:#}");
    assert_eq!(out["cloud_poll"], "usage poll not_yet_named", "{out:#}");
    let colors = out["poll_colors"].as_array().expect("poll colors");
    assert_eq!(colors.len(), 2, "{out:#}");
    assert_eq!(
        colors[0], colors[1],
        "an unknown token is colored apart: {out:#}"
    );
    assert_eq!(out["api_key_poll"], Value::Null, "{out:#}");
}

/// A failed poll reads in words, and its raw token is the line's title and
/// visually hidden text, as Now carries an attention item's raw token: no
/// visible line of its own, and a screen reader hears it. A result token
/// this build does not know is shown as sent, with its token too.
///
/// Mutation checks: print `poll.last_result` as sent in acctPollText -> red
/// (the seat line reads "usage poll timeout"); drop the title in
/// acctPollLine -> red (`raw` is null); drop rawTokenText -> red (nothing
/// hidden).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_accounts_failed_poll_reads_in_words_with_its_token_in_the_title() {
    let out = accounts_scenario("accounts-poll-result");
    let (seat, codex) = (&out["seat"], &out["codex"]);

    assert_eq!(
        seat["text"], "usage poll failed (timed out) 1 min ago - failing for 2 min - next in 4 min",
        "{out:#}"
    );
    let raw = &seat["raw"];
    assert_eq!(raw["text"], "timeout", "{out:#}");
    assert_eq!(raw["hidden"], serde_json::json!([" (timeout)"]), "{out:#}");
    assert!(
        text(&raw["name"], "the spoken line").ends_with("(timeout)"),
        "{out:#}"
    );
    assert!(
        text(&codex["text"], "the Codex line").starts_with("usage poll not_yet_named 1 min ago"),
        "{out:#}"
    );
    assert_eq!(codex["raw"]["text"], "not_yet_named", "{out:#}");
}

/// A poll that brought the reading the row shows, with no failing run,
/// draws no poll line: the windows already say how old the reading is.
///
/// Mutation check: make acctPollIsCalm return false -> red (the line reads
/// "usage poll read accepted").
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_accounts_a_healthy_poll_draws_no_line() {
    let out = accounts_scenario("accounts-poll-healthy");

    assert_eq!(out["seat"], Value::Null, "{out:#}");
}

/// A poll that answered after the reading the row shows says so instead of
/// claiming a fresh read: the seat whose newest window predates the
/// accepted poll, and the Codex row that shows no reading after a poll that
/// reported no windows. The Codex row keeps its `no_windows` token; the
/// seat, accepted, has none. These lines show because something is off,
/// which is the shown case of the healthy poll's hidden line.
///
/// Mutation check: make acctPollBroughtNoReading return false -> red (the
/// seat draws no line, Codex reads "usage poll read, no usage windows").
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_accounts_poll_without_a_new_reading_says_so() {
    let out = accounts_scenario("accounts-poll-no-new-reading");

    assert_eq!(
        out["seat"]["text"], "usage poll answered under 1 min ago, no new reading - next in 4 min",
        "{out:#}"
    );
    assert_eq!(out["seat"]["raw"], Value::Null, "{out:#}");
    assert_eq!(
        out["codex"]["text"], "usage poll answered under 1 min ago, no new reading",
        "{out:#}"
    );
    assert_eq!(out["codex"]["raw"]["text"], "no_windows", "{out:#}");
}

/// An Accounts row and its meter are the same DOM nodes across two changed
/// rounds, and the meter's figure shows each round's value.
///
/// Mutation check: replace the Idiomorph call in morphPanel with
/// `parent.replaceChildren(node)` -> red (a new row node every round).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_accounts_row_is_the_same_node_across_a_refresh() {
    let out = accounts_scenario("accounts-row-kept");
    let rounds = out["rounds"].as_array().expect("rounds observed");
    assert_eq!(rounds.len(), 2, "{out:#}");
    let obs: Vec<&Value> = std::iter::once(&out["baseline"]).chain(rounds).collect();

    for (i, o) in obs.iter().enumerate() {
        assert_eq!(o["same_node"], true, "observation {i}: {o:#}");
        assert_eq!(o["same_meter"], true, "observation {i}: {o:#}");
        assert_eq!(o["connected"], true, "observation {i}: {o:#}");
    }
    for pair in obs.windows(2) {
        assert_ne!(
            pair[0]["figure"], pair[1]["figure"],
            "positive control: the round repainted the figure: {obs:#?}"
        );
    }
}

/// A Codex window of 18000 s is labelled `5 h`, never "weekly"; each window
/// is named from its own length.
///
/// Mutation check: label every window `weekly` in windowLabel
/// (dash_10_format.js) -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_accounts_codex_five_hour_window_is_labelled_from_its_length() {
    let out = accounts_scenario("accounts-windows");

    assert_eq!(out["five_hour"]["label"], "5 h", "{out:#}");
    assert_eq!(out["week"]["label"], "7 days", "{out:#}");
    assert_eq!(out["month"]["label"], "30 days", "{out:#}");
    assert!(
        !text(&out["codex_text"], "the Codex row").contains("weekly"),
        "{out:#}"
    );
}

/// A meter is calm, then amber with "nearly used" past 90%, then red with
/// "at limit"; the used share always shows beside the color as a bare
/// percent ("used" is said once, in the column head), and the room left,
/// its complement, is not repeated (positive control: the used share is
/// drawn).
///
/// Mutation check: append a `<n>% left` span in acctWindow -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_accounts_meter_names_its_level_beside_its_color() {
    let out = accounts_scenario("accounts-windows");
    let (calm, near, full) = (&out["five_hour"], &out["week"], &out["month"]);

    assert_eq!(calm["used"], "50%", "{out:#}");
    for seen in [calm, near, full, &out["polled"], &out["stale"]] {
        let shown = text(&seen["shown"], "a window's shown text");
        assert!(
            !shown.contains("left") && !shown.contains("room"),
            "{seen:#}"
        );
    }
    assert_eq!(calm["level"], Value::Null, "{out:#}");
    assert_eq!(near["used"], "95%", "{out:#}");
    assert_eq!(near["level"], "nearly used", "{out:#}");
    assert_eq!(full["used"], "100%", "{out:#}");
    assert_eq!(full["level"], "at limit", "{out:#}");
    assert_ne!(calm["fill"], near["fill"], "{out:#}");
    assert_ne!(near["fill"], full["fill"], "{out:#}");
    assert_ne!(calm["fill"], full["fill"], "{out:#}");
}

/// A fresh window shows its reset under the bar and no notes line: its
/// age and source are the tooltip and the spoken name, never shown. A stale
/// one shows its age and source with the stale mark under the bar, its text
/// muted at full opacity rather than recolored or faded.
///
/// Mutation checks: drop the stale mark in acctWindowNotes -> red; show the
/// reading line for every window in acctWindowNotes -> red (the fresh window
/// shows it); restore `.meter--stale { opacity: 0.6; }` -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_accounts_stale_window_shows_its_age_and_mark() {
    let out = accounts_scenario("accounts-windows");
    let (fresh, stale) = (&out["polled"], &out["stale"]);

    assert_eq!(fresh["meta"], Value::Null, "{out:#}");
    assert!(
        !text(&fresh["shown"], "the fresh window").contains("ago"),
        "{out:#}"
    );
    assert_eq!(
        fresh["title"], "read 1 min ago - from the usage poll",
        "{out:#}"
    );
    assert!(
        text(&fresh["name"], "the fresh name").ends_with(" - read 1 min ago - from the usage poll"),
        "{out:#}"
    );
    assert_eq!(fresh["stale_mark"], Value::Null, "{out:#}");
    assert_eq!(fresh["opacity"], "1", "{out:#}");
    assert_eq!(stale["label"], "7 days - opus", "{out:#}");
    assert_eq!(stale["reset"], "reset time not reported", "{out:#}");
    assert!(
        text(&stale["meta"], "the stale meta").starts_with("read 3 h ago - from a response"),
        "{out:#}"
    );
    assert_eq!(stale["stale_mark"], "Stale", "{out:#}");
    assert_eq!(stale["opacity"], "1", "stale text is not dimmed: {out:#}");
    assert_eq!(
        stale["used_color"], stale["label_color"],
        "a stale figure takes the muted label color: {out:#}"
    );
    assert_ne!(
        fresh["used_color"], fresh["label_color"],
        "control: a fresh figure is brighter than its label: {out:#}"
    );
    assert_eq!(stale["level"], Value::Null, "{out:#}");
}

/// The fixture panel's clock, which every reset in `accounts-resets` is
/// placed against; the browser reads it in `BROWSER_TIME_ZONE` (UTC+05:30),
/// where it is Wednesday 17:30.
const RESETS_AS_OF_MS: i64 = crate::handlers::status::panel_fixtures::FIXTURE_NOW_MS;

/// Each started window names its reset under the bar as the weekday and
/// 24-hour time on the browser's clock, then the span to it: within six
/// days the weekday alone, from six days on the date too. A window not
/// started says "not started" and no time, though it carries a provisional
/// reset; one whose reset is behind the panel's clock says it passed.
///
/// Mutation checks, in windowResetText / resetClockText: read the clock with
/// getUTCHours -> red (`16:10`); drop the `started === 'no'` test -> red (the
/// unstarted window shows a time); set RESET_DATED_MS to 5 days -> red
/// (`days` gains a date).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_accounts_window_shows_its_reset_as_local_day_and_time() {
    let out = accounts_scenario("accounts-resets");

    assert_eq!(out["as_of_ms"], RESETS_AS_OF_MS, "{out:#}");
    assert_eq!(out["soon"]["reset"], "resets Wed 21:40 (in 4 h)", "{out:#}");
    assert_eq!(
        out["days"]["reset"], "resets Tue 13:30 (in 5 days)",
        "{out:#}"
    );
    assert_eq!(
        out["dated"]["reset"], "resets Thu 26 Nov 17:30 (in 8 days)",
        "{out:#}"
    );
    assert_eq!(out["unstarted"]["reset"], "not started", "{out:#}");
    assert!(
        !text(&out["unstarted"]["shown"], "the unstarted window").contains(':'),
        "no clock time on an unstarted window: {out:#}"
    );
    assert_eq!(out["passed"]["reset"], "reset time passed", "{out:#}");
}

/// A window's spoken name reads its length, its used share, its reset and,
/// for a fresh reading, its age and source, which are not on screen; a
/// stale one shows them with its mark, and the reset still reads under the
/// bar.
///
/// Mutation checks: leave the sr-only reading out of usageMeter -> red;
/// mark the reset line `aria-hidden` in usageMeter -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_accounts_a_fresh_age_is_spoken_and_a_stale_one_shown() {
    let out = accounts_scenario("accounts-resets");
    let (fresh, stale) = (&out["soon"], &out["stale"]);

    assert_eq!(
        fresh["name"], "5 h 30% resets Wed 21:40 (in 4 h) - read 1 min ago - from the usage poll",
        "{out:#}"
    );
    assert!(
        !text(&fresh["shown"], "the fresh window").contains("read "),
        "{out:#}"
    );
    assert!(
        text(&stale["shown"], "the stale window").contains("read 3 h ago - from a response"),
        "{out:#}"
    );
    assert_eq!(stale["stale_mark"], "Stale", "{out:#}");
}

/// A stopped driver reads "Stopped" in amber while a running one reads
/// "Running" in another color.
///
/// Mutation check: drop the `acct-driver--stopped` class in acctDriverBlock
/// -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_accounts_stopped_driver_reads_amber() {
    let out = accounts_scenario("accounts-drivers");
    let (running, stopped) = (&out["refresh"], &out["poll"]);

    assert_eq!(out["title"], "Background jobs", "{out:#}");
    assert_eq!(out["hint"], "Since restart", "{out:#}");

    assert_eq!(running["state"], "Running", "{out:#}");
    assert_eq!(running["stopped_class"], false, "{out:#}");
    assert_eq!(stopped["state"], "Stopped", "{out:#}");
    assert_eq!(stopped["stopped_class"], true, "{out:#}");
    assert_ne!(running["state_color"], stopped["state_color"], "{out:#}");
    assert_ne!(running["dot"], stopped["dot"], "{out:#}");
}

/// A driver's keys: "Last clean sweep" only when it differs from the last
/// sweep (shown on the poll driver, hidden on the refresh driver), the
/// sweep count as the last sweep's title and spoken text, and the failures
/// as retryable and permanent.
///
/// Mutation checks: push "Last clean sweep" unconditionally in
/// acctDriverBlock -> red (the refresh driver lists it); drop the sweeps
/// hint -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_accounts_driver_keys_say_only_what_differs() {
    let out = accounts_scenario("accounts-drivers");
    let (clean, unclean) = (&out["refresh"], &out["poll"]);

    assert_eq!(
        clean["keys"],
        serde_json::json!(["Last sweep", "Retryable failures", "Permanent failures"]),
        "{out:#}"
    );
    assert_eq!(
        unclean["keys"],
        serde_json::json!([
            "Last sweep",
            "Last clean sweep",
            "Retryable failures",
            "Permanent failures"
        ]),
        "{out:#}"
    );
    assert_eq!(clean["sweep_title"], "1392 sweeps since restart", "{out:#}");
    assert!(
        text(&clean["sweep_name"], "the spoken key").contains("1392 sweeps since restart"),
        "{out:#}"
    );
}

/// Every job card key reads on one line at 720 px and at 1440 px with 200%
/// text, "permanent failures" (the longest) included, and within one card
/// every key starts at one x and every value at another, to the right of
/// the longest key.
///
/// Mutation check: drop the `.acct-driver .deflist` key column rule from
/// dash_tabs.css -> red at 720 px ("permanent failures" runs over two
/// lines in the shared fixed key column).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_accounts_job_card_keys_keep_one_line() {
    for (width, font_px) in [(720_u32, 16_u32), (1440, 32)] {
        let scenario = browser::Scenario {
            name: "accounts-driver-key-lines",
            hash: "accounts",
            snippets: &[ACCOUNTS_DRIVER],
            budget_ms: ACCOUNTS_BUDGET_MS,
        };
        let window = format!("--window-size={width},900");
        let preferences = json!({ "webkit": { "webprefs": { "default_font_size": font_px } } });
        let out = browser::run_scenario_in_profile(&scenario, &[&window], &preferences).result;
        let at = format!("{width} px at {font_px} px text");
        assert_eq!(out["inner_width"].as_u64(), Some(u64::from(width)), "{at}");
        assert_eq!(
            out["root_font_px"].as_f64(),
            Some(f64::from(font_px)),
            "{at}"
        );
        let cards = out["cards"].as_array().expect("the job cards");
        assert_eq!(cards.len(), 2, "{at}: {out:#}");
        for keys in cards {
            let keys = keys.as_array().expect("a card's keys");
            assert!(
                keys.iter().any(|k| k["key"] == "Permanent failures"),
                "positive control: the longest key is drawn: {at}: {out:#}"
            );
            for key in keys {
                assert_eq!(key["lines"], 1, "{at}: a key wraps: {key:#}");
            }
            for edge in ["key_left", "value_left"] {
                assert!(
                    keys.iter().all(|k| k[edge] == keys[0][edge]),
                    "{at}: the {edge} edges differ in one card: {out:#}"
                );
            }
        }
    }
}

/// An answer's request count as an account's requests cell shows it.
fn req_text(answer: &Value) -> String {
    answer
        .as_u64()
        .unwrap_or_else(|| panic!("a request count: {answer}"))
        .to_string()
}

/// Each row's traffic comes from the seat group whose account is exactly
/// the row's key: a group for a login not in config (`anthropic#retired`)
/// and one whose key differs from a configured account only in case
/// (`CODEX`) create no row and land on none, and the same seat listed under
/// two pools shows one count under each.
///
/// Mutation check: key the join on `g.account.toLowerCase()` in
/// acctSeatTraffic -> red (the Codex row shows the `CODEX` group's count).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_accounts_traffic_joins_seat_groups_on_the_exact_account_key() {
    let out = accounts_scenario("accounts-traffic");

    let answered: Vec<&str> = out["answered_accounts"]
        .as_array()
        .expect("the answer's accounts")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    for decoy in ["anthropic#retired", "CODEX"] {
        assert!(
            answered.contains(&decoy),
            "positive control: the answer carried `{decoy}`: {out:#}"
        );
    }
    let rows = out["row_accounts"].as_array().expect("row accounts");
    assert_eq!(rows.len(), 6, "{out:#}");
    for decoy in ["anthropic#retired", "CODEX"] {
        assert!(
            !rows.iter().any(|r| r == decoy),
            "`{decoy}` became a row: {out:#}"
        );
    }
    assert_eq!(
        out["traffic_lines"], 6,
        "one requests cell per row: {out:#}"
    );
    let seat_req = req_text(&out["answered_seat_requests"]);
    assert_eq!(out["seat"]["req"], seat_req.as_str(), "{out:#}");
    assert_eq!(out["seat_in_backup"]["req"], seat_req.as_str(), "{out:#}");
    assert_eq!(out["codex"]["req"], Value::Null, "{out:#}");
    assert_eq!(out["codex"]["note"], "no traffic today", "{out:#}");
    assert_ne!(
        req_text(&out["answered_decoy_requests"]),
        seat_req,
        "positive control: the decoy's count is its own: {out:#}"
    );
}

/// A configured account with no seat group reads as having no traffic in
/// the range, in words, never as 0, whatever its credential kind.
///
/// Mutation check: make acctNoTrafficText answer `0 req` -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_accounts_an_account_with_no_seat_group_shows_no_traffic_not_zero() {
    let out = accounts_scenario("accounts-traffic");

    let codex = text(&out["codex"]["text"], "the Codex traffic line");
    assert_eq!(codex, "no traffic today", "{out:#}");
    assert!(!codex.contains('0'), "{out:#}");
    assert_eq!(out["cloud"]["note"], "no traffic today", "{out:#}");
    assert!(
        out["seat"]["req"].is_string(),
        "positive control: a row with a group shows its count: {out:#}"
    );
}

/// The seat answer the endpoint serves carries a group for the API-key
/// entry's own account, and its row shows that group's requests and cost;
/// an API-key row and a cloud row with no group read "no traffic", and no
/// row says its traffic is not recorded.
///
/// Mutation check: restore the non-subscription branch of acctNoTrafficText
/// -> red (the idle rows read "not recorded per account ...").
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_accounts_an_api_key_row_shows_its_own_traffic() {
    let out = accounts_scenario("accounts-traffic-entry");

    let served: Vec<&str> = out["served_accounts"]
        .as_array()
        .expect("the served accounts")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        served.contains(&"#anthropic") && served.contains(&"#compat"),
        "positive control: the endpoint fixture serves the API-key groups: {out:#}"
    );
    assert_eq!(
        out["api_key"]["req"],
        req_text(&out["answered_api_key_requests"]).as_str(),
        "{out:#}"
    );
    assert!(out["api_key"]["cost"]["shown"].is_string(), "{out:#}");
    assert_eq!(out["compat"]["note"], "no traffic today", "{out:#}");
    assert_eq!(out["cloud"]["note"], "no traffic today", "{out:#}");
    assert!(
        !text(&out["page_text"], "the Accounts body").contains("not recorded per account"),
        "{out:#}"
    );
}

/// A seat answer whose groups carry no account identity (a payload of
/// another grouping) is not read as the accounts' traffic: every line says
/// the traffic is not available, none says there was none, and the rows and
/// windows still render.
///
/// Mutation check: drop the seat-grouping check in acctSeatTraffic -> red
/// (every row reads "no traffic today").
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_accounts_a_payload_not_grouped_by_seat_is_never_read_as_traffic() {
    let out = accounts_scenario("accounts-traffic-not-seat");

    assert_eq!(out["seat"]["note"], "not available", "{out:#}");
    assert_eq!(out["codex"]["note"], "not available", "{out:#}");
    assert_eq!(out["seat"]["req"], Value::Null, "{out:#}");
    assert_eq!(
        out["rows"], 6,
        "positive control: the rows still render: {out:#}"
    );
    assert_eq!(out["error_cards"], 0, "{out:#}");
}

/// Each account's traffic cells draw its cost as the one estimated figure,
/// by the same table of rows the Now tile is checked against. Whatever the
/// sources, the column's head carries the one explanation and no star or
/// note is left anywhere on the view. A dollar figure that leaves something
/// out shows "some prices missing" with it, a dash that does "no price", and
/// no other figure shows either. The cell is spoken as its figure alone,
/// whose hidden text says what is left out.
///
/// Mutation checks: estimatedCost summing `cost_usd` and
/// `equivalent_cost_usd` -> red (configured credential only); a star
/// appended to the figure -> red; drop pricesMissingNote in acctCostNode ->
/// red; `aria-hidden` dropped in pricesMissingNote -> red; one word for both in pricesMissingNote -> red; the cost head built
/// without its title -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_accounts_traffic_cost_is_one_estimated_figure() {
    use super::browser_tiles::{
        assert_cost_figure, assert_cost_label, assert_no_old_cost_mark, cost_rows, cost_scenario,
    };
    let rows = cost_rows();

    let out = cost_scenario(
        "accounts-traffic-cost-rows",
        "accounts",
        ACCOUNTS_DRIVER,
        ACCOUNTS_BUDGET_MS * 3,
    );

    let seen = out.as_array().expect("one observation per row");
    assert_eq!(seen.len(), rows.len(), "{out:#}");
    for (row, obs) in rows.iter().zip(seen) {
        assert_cost_figure(&obs["seat"]["cost"], row, "the seat line");
        let cells = text(&obs["seat"]["text"], "the traffic cells");
        row.assert_note(cells, &obs["seat"]);
        assert_eq!(
            obs["seat"]["cost_cell_name"], row.spoken,
            "{}: the visible word is spoken too: {obs:#}",
            row.name
        );
        assert_cost_label(&obs["label"], row.name);
        assert_no_old_cost_mark(&obs["old_marks"], row.name);
    }
}

/// A configured credential's line and a managed login's read alike, each a
/// plain dollar figure.
///
/// Mutation check: drop the `$` mark in estimatedCostFigure -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_accounts_traffic_cost_reads_alike_for_every_credential() {
    let out = accounts_scenario("accounts-traffic");

    assert_eq!(out["seat"]["cost"]["shown"], "$1.23", "{out:#}");
    assert_eq!(out["api_key"]["cost"]["shown"], "$0.500", "{out:#}");
    assert_eq!(out["compat"]["cost"]["shown"], "$0.250", "{out:#}");
}

/// A provider scope carried in from another view narrows the seat QUERY;
/// Accounts says so once, on the scope strip with the control that lifts it,
/// and in the no-traffic words, while every row still lists. No other
/// heading repeats the scope.
///
/// Mutation check: drop the scope strip in buildAccounts -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_accounts_a_provider_scope_is_named_and_can_be_lifted() {
    let report = accounts_scenario_at("accounts-traffic-scoped", "accounts?scope=claude-seat");
    let out = &report.result;

    let seat_query = report
        .requests
        .iter()
        .filter(|r| r["method"] == "QUERY")
        .filter_map(|r| r["body"].as_str())
        .map(|b| serde_json::from_str::<Value>(b).expect("a JSON body"))
        .find(|b| b["group_by"] == "seat")
        .unwrap_or_else(|| panic!("a seat QUERY: {:#?}", report.requests));
    assert_eq!(seat_query["provider"], "claude-seat", "{seat_query}");
    assert!(out["head"].is_null(), "no traffic heading: {out:#}");
    assert_eq!(out["scope_title"], "Scoped to claude-seat", "{out:#}");
    assert_eq!(
        out["scope_hint"], "The traffic lines count this provider only",
        "{out:#}"
    );
    assert_eq!(
        out["codex_note"], "no traffic through claude-seat today",
        "{out:#}"
    );
    assert_eq!(out["reset"], "All providers", "{out:#}");
    assert_eq!(out["rows"], 6, "{out:#}");
}

/// The traffic lines move with the picker, which is live on Accounts and
/// names what each range covers; no heading of its own repeats the range.
/// While the new range's answer is out the lines say so; every login, window
/// and poll line reads the same before, during and after, in the same
/// nodes, and the account section is never marked pending.
///
/// Mutation check: give `accounts` the span `'current state'` in VIEWS ->
/// red (the picker is dimmed and Week never applies).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_accounts_traffic_follows_the_range_and_nothing_else_does() {
    let out = accounts_scenario("accounts-traffic-range");
    let (today, held, week) = (&out["today"], &out["held"], &out["week"]);

    for seen in [today, held, week] {
        assert!(seen["head"].is_null(), "no traffic heading: {out:#}");
    }
    assert_eq!(today["windowless"], "false", "{out:#}");
    assert_eq!(today["covers_hidden"], false, "{out:#}");
    assert_eq!(today["covers"], "since 00:00 local time", "{out:#}");
    assert_eq!(week["covers"], "since Monday 00:00 local time", "{out:#}");
    assert_eq!(week["week_pressed"], "true", "{out:#}");

    assert_eq!(
        today["seat"]["req"],
        req_text(&out["today_requests"]).as_str(),
        "{out:#}"
    );
    assert_eq!(held["seat"]["note"], "Loading", "{out:#}");
    assert_eq!(
        week["seat"]["req"],
        req_text(&out["week_requests"]).as_str(),
        "{out:#}"
    );
    assert_ne!(
        today["seat"]["req"], week["seat"]["req"],
        "positive control: the week answer carried other figures: {out:#}"
    );

    for (when, seen) in [("held", held), ("week", week)] {
        assert_eq!(seen["rows"], today["rows"], "{when}: {out:#}");
        assert_eq!(seen["seat_row_kept"], true, "{when}: {out:#}");
        assert_eq!(seen["window_kept"], true, "{when}: {out:#}");
        assert_eq!(seen["pools_pending"], false, "{when}: {out:#}");
        assert_eq!(seen["pools_skeleton"], false, "{when}: {out:#}");
    }
    assert!(
        !today["rows"].as_array().expect("rows").is_empty(),
        "positive control: the rows were read: {out:#}"
    );
}

/// Whether `code` (comments stripped) reads a `quota` member, in either
/// spelling.
fn reads_quota_member(code: &str) -> bool {
    let code = compact(code);
    code.contains(".quota") || code.contains("['quota']") || code.contains("[\"quota\"]")
}

/// No page code reads the usage panel's per-seat quota any more: the
/// Accounts view reads every window from the accounts panel, and the quota
/// tile, its window map and the Health pool and driver sections are gone.
/// Positive control: the same scan flags the read the old tile made.
///
/// Mutation check: restore `rec.data.quota.forEach(...)` in any part -> red.
#[test]
fn no_page_code_reads_the_usage_quota() {
    let code = strip_js_comments(&script());

    assert!(
        code.contains("accountsPoolSection"),
        "positive control: the scan reads the assembled script"
    );
    assert!(
        reads_quota_member("rec.data.quota.forEach(f);"),
        "positive control: the scan flags a quota read"
    );
    assert!(
        !reads_quota_member(&code),
        "the page still reads a `quota` member"
    );
    for retired in [
        "QUOTA_WINDOW",
        "quotaTile",
        "healthQuotaSection",
        "healthPoolSection",
        "healthDriverSection",
    ] {
        assert!(!code.contains(retired), "`{retired}` remains in the script");
    }
}

/// A seat a pool holds back reads "<rank> in <pool> for <model>" for each
/// model that holds it back, with its reason in plain words and the token in
/// the title; an unavailable seat reads "not ranked" with its reason and no
/// number. A model of the same pool that ranks the seat on pace draws no
/// line. The same seat under two pool groups shows the same entries under
/// each; a reason this build has no words for is shown as sent, in the same
/// color, and is told rather than taken for routine.
///
/// Mutation check: print `seat.rank` unguarded in acctPlaceEntry -> red
/// (the unavailable entry reads `rank null of 1`).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_accounts_seat_shows_its_rank_and_reason_per_pool_and_model() {
    let out = accounts_scenario("accounts-placement");

    let seat_entries = serde_json::json!([
        "not ranked in claude-pool for claude-opus-4-7 - breaker open after repeated failures"
    ]);
    assert_eq!(out["seat"]["entries"], seat_entries, "{out:#}");
    assert_eq!(
        out["seat"]["titles"],
        serde_json::json!(["breaker_open"]),
        "{out:#}"
    );
    assert_eq!(out["seat_in_backup"]["entries"], seat_entries, "{out:#}");
    assert_eq!(
        out["codex"]["entries"],
        serde_json::json!(["rank 2 of 2 in claude-pool - not_yet_named"]),
        "{out:#}"
    );
    let colors = out["reason_colors"].as_array().expect("reason colors");
    assert_eq!(colors.len(), 2, "{out:#}");
    assert!(colors.iter().all(|c| *c == colors[0]), "{out:#}");
}

/// The rank joins on the exact account key: a ranking whose seats are the
/// labeled seat's key in another case (held back, so a join would draw it),
/// its provider entry name and a forwarding member adds no entry to any row,
/// and a row no ranking names shows no placement and no rank text at all.
///
/// Mutation check: key the join on `seat.account.toLowerCase()` in
/// acctPlacementIndex -> red (the seat gains a `claude-haiku-4-5` entry).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_accounts_rank_joins_on_the_exact_account_key() {
    let out = accounts_scenario("accounts-placement");

    let seat_entries = out["seat"]["entries"].as_array().expect("seat entries");
    assert!(
        seat_entries
            .iter()
            .all(|e| !text(e, "an entry").contains("claude-haiku-4-5")),
        "{out:#}"
    );
    assert_eq!(
        seat_entries.len(),
        1,
        "positive control: the seat's own held-back ranking is drawn: {out:#}"
    );
    assert_eq!(out["api_key_places"], 0, "{out:#}");
    let api_key = text(&out["api_key_text"], "the API-key row");
    assert!(
        !api_key.contains("rank") && !api_key.contains("placement"),
        "{out:#}"
    );
}

/// A window a complete report omitted reads "From an earlier report"
/// beside its meter, in the stale mark's neutral color; a window not kept
/// carries no such label. A window both kept and stale shows both marks.
///
/// Mutation checks: drop the kept label in acctWindowNotes -> red; draw the
/// kept label only when the window is not stale -> red (`stale` and `mark`
/// do not both appear).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_accounts_kept_window_is_labelled_and_keeps_its_meter() {
    let out = accounts_scenario("accounts-placement");
    let kept = &out["kept"];

    assert_eq!(kept["mark"], "From an earlier report", "{out:#}");
    assert_eq!(kept["stale"], "Stale", "{out:#}");
    assert_eq!(kept["meter"], true, "{out:#}");
    assert_eq!(kept["used"], "42%", "{out:#}");
    assert_eq!(kept["mark_color"], kept["stale_color"], "{out:#}");
    assert_eq!(kept["mark_border"], kept["stale_border"], "{out:#}");
    assert_eq!(out["plain_mark"], Value::Null, "{out:#}");
    assert_eq!(
        out["plain_meter"], true,
        "positive control: the plain window is drawn: {out:#}"
    );
}

/// A logged-out seat draws no placement line: its red tag and cause line
/// already say why no pool ranks it. Served the same ranking once its login
/// is usable, the seat keeps the line for the model that does not rank it
/// (positive control; its first place on pace for the other model says
/// nothing).
///
/// Mutation check: drop the unusable test in acctRowPlacement -> red (the
/// logged-out seat draws "not ranked ... for claude-opus-4-7").
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_accounts_an_unusable_seat_draws_no_placement_line() {
    let out = accounts_scenario("accounts-placement-unusable");
    let (unusable, usable) = (&out["unusable"], &out["usable"]);

    assert_eq!(unusable["login"], "unusable", "{out:#}");
    assert!(
        unusable["cause"].as_str().is_some_and(|c| !c.is_empty()),
        "the cause line gives the reason: {out:#}"
    );
    assert_eq!(unusable["places"], 0, "{out:#}");
    assert_eq!(usable["login"], "logged in", "{out:#}");
    assert_eq!(usable["places"], 1, "{out:#}");
    assert_eq!(
        usable["entries"],
        json!([
            "not ranked in claude-pool for claude-opus-4-7 - breaker open after repeated failures"
        ]),
        "{out:#}"
    );
}

/// A panel that carries no ranking draws every row with no placement line
/// and no error. A ranking that is not a list of pools, a pool and model
/// ranking with no seats, and one naming the same account twice are each a
/// malformed payload, shown as the section's error card rather than as rows
/// with a rank line missing, drawn twice or counted against the wrong
/// total. The accounts-placement scenario is the control that a ranking of
/// distinct accounts draws.
///
/// Mutation checks, in acctPlacementIndex: return the empty index for any
/// non-object placement -> red (`malformed` draws rows); drop the empty-seats
/// test -> red (`no_seats`); drop the repeated-account test -> red
/// (`repeated`).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_accounts_absent_ranking_draws_no_rank_and_a_malformed_one_errors() {
    let out = accounts_scenario("accounts-placement-shapes");
    let absent = &out["absent"];

    assert_eq!(absent["places"], 0, "{out:#}");
    assert_eq!(absent["error_cards"], 0, "{out:#}");
    assert!(
        absent["rows"].as_u64().is_some_and(|n| n > 0),
        "positive control: the rows are drawn: {out:#}"
    );
    for case in ["malformed", "no_seats", "repeated"] {
        let seen = &out[case];
        assert_eq!(seen["rows"], 0, "{case}: {out:#}");
        assert_eq!(seen["places"], 0, "{case}: {out:#}");
        assert_eq!(seen["error_cards"], 1, "{case}: {out:#}");
    }
}

/// A seat a pool holds back for every model reads the standing two of them
/// share once, naming no model, and lists by name only the model that stands
/// otherwise. In a pool that ranks a seat on a routine reason (pace,
/// unstarted, no limits) for some models, only the models that hold it back
/// are drawn, each by name; a pool that ranks every model routinely draws
/// nothing, so the API-key entry ranked only on pace has no placement at
/// all, nor does a pool of one ranking the seat first. A seat not ranked
/// keeps its line whatever the reason token.
///
/// Mutation checks: make acctHeldBack return true -> red (Codex reads
/// `rank 1 of 3 in claude-pool - ranked on usage pace` and the API-key row
/// gains a line); in acctPoolPlaceLines, push every held place with its
/// model -> red (three lines for the seat); drop the rank test in
/// acctHeldBack -> red (Codex loses the `solo-gap` line).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_accounts_only_a_held_back_standing_draws_a_line() {
    let out = accounts_scenario("accounts-placement-collapsed");

    assert_eq!(
        out["seat"]["entries"],
        json!([
            "rank 3 of 3 in claude-pool - little room left in a usage window",
            "not ranked in claude-pool for claude-opus-4-7 - rate limited"
        ]),
        "{out:#}"
    );
    assert_eq!(
        out["codex"]["entries"],
        json!([
            "rank 2 of 3 in claude-pool for claude-opus-4-7 - its usage reading is stale",
            "not ranked in solo-down - breaker open after repeated failures",
            "not ranked in solo-gap - its usage windows have not started"
        ]),
        "{out:#}"
    );
    assert_eq!(out["api_key_places"], 0, "{out:#}");
    assert!(
        !text(&out["api_key_text"], "the API-key row").contains("rank"),
        "{out:#}"
    );
}

/// A seat reporting one window twice (the same length and scope), or a
/// window whose scope is not text, has no single column to sit in, so the
/// accounts section shows its error card rather than a row with a meter
/// missing or drawn twice; the jobs section beside it still renders. The
/// served panel draws its rows (control).
///
/// Mutation checks, in acctWindowsByKey: drop the repeated-key throw ->
/// red (`repeated` draws rows); drop the scope type test -> red (`scope`
/// draws rows).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_accounts_a_window_reported_twice_is_a_malformed_payload() {
    let out = accounts_scenario("accounts-window-shapes");

    assert!(
        out["served"]["rows"].as_u64().is_some_and(|n| n > 0),
        "positive control: the served rows draw: {out:#}"
    );
    assert_eq!(out["served"]["error_cards"], 0, "{out:#}");
    for case in ["repeated", "scope"] {
        let seen = &out[case];
        assert_eq!(seen["rows"], 0, "{case}: {out:#}");
        assert_eq!(seen["error_cards"], 1, "{case}: {out:#}");
        assert_eq!(seen["jobs"], true, "{case}: {out:#}");
    }
}

/// A running poll driver whose poll the config switches off reads "Off" in
/// the neutral color, with no account configured to say so; one that is not
/// running still reads "Stopped" in amber. The refresh driver beside it
/// keeps its own state (control). With sweeps already counted, the job that
/// is off shows its name and "Off" alone; the stopped one keeps its rows.
///
/// Mutation checks: pass `false` for the switch in accountsDriverSection ->
/// red ("Running"); test the switch before `running` in acctDriverBlock ->
/// red (the stopped driver reads "Off"); draw the rows in every state ->
/// red (the job that is off lists its last sweep).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_accounts_a_switched_off_poll_reads_off_and_a_stopped_one_stopped() {
    let seen = |running: bool, theme: &'static str| {
        let set = format!("window.routectlPollRunning = {running};");
        let snippets: &'static [&'static str] =
            Box::leak(vec![&*Box::leak(set.into_boxed_str()), ACCOUNTS_DRIVER].into_boxed_slice());
        browser::run_scenario_with(
            &browser::Scenario {
                name: "accounts-poll-switched-off",
                hash: "accounts",
                snippets,
                budget_ms: ACCOUNTS_BUDGET_MS,
            },
            &[theme],
        )
        .result
    };
    for theme in [
        "--blink-settings=preferredColorScheme=0",
        "--blink-settings=preferredColorScheme=1",
    ] {
        let (off, stopped) = (seen(true, theme), seen(false, theme));

        assert_eq!(off["poll"]["state"], "Off", "{off:#}");
        assert_eq!(off["poll"]["dot"], off["poll"]["neutral"], "{off:#}");
        assert_eq!(
            off["poll"]["state_color"], off["refresh"]["state_color"],
            "{off:#}"
        );
        assert_eq!(off["refresh"]["state"], "Running", "{off:#}");
        assert_ne!(off["refresh"]["dot"], off["poll"]["neutral"], "{off:#}");
        assert_eq!(off["poll"]["shown"], "Usage pollOff", "{off:#}");
        assert_eq!(
            stopped["poll"]["keys"],
            json!([
                "Last sweep",
                "Last clean sweep",
                "Retryable failures",
                "Permanent failures"
            ]),
            "{stopped:#}"
        );
        assert_eq!(
            stopped["poll"]["sweep_title"], "2 sweeps since restart",
            "{stopped:#}"
        );
        assert_eq!(stopped["poll"]["state"], "Stopped", "{stopped:#}");
        assert_eq!(stopped["poll"]["stopped_class"], true, "{stopped:#}");
        assert_ne!(stopped["poll"]["dot"], off["poll"]["dot"], "{stopped:#}");
    }
}
