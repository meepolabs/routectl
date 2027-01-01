// The review cases on Now and Accounts in a real headless Chrome: each case
// served as its builders make it, and the signature a reviewer looks for
// read back from the drawn page. `include!`d into a child module of
// `page::tests`; the scenarios live in page_browser_cases_driver.js. The
// review server a reviewer browses a case on lives here too, as an ignored
// test whose name keeps it out of the browser test filter.

use serde_json::{Value, json};

use crate::handlers::status::panel_fixtures::FIXTURE_NOW_MS;
use crate::handlers::status::ui_case_fixtures::{CaseSource, UiCase};

const CASES_DRIVER: &str = include_str!("page_browser_cases_driver.js");

const CASE_BUDGET_MS: u64 = 40_000;

/// Room for six views to open and draw one after another.
const DENSE_BUDGET_MS: u64 = 120_000;

/// Room for the failed rounds' backoff steps.
const OUTAGE_BUDGET_MS: u64 = 150_000;

const LISTEN: &str = "127.0.0.1:8787";

/// The variable naming the case the review server serves.
const REVIEW_CASE_ENV: &str = "ROUTECTL_UI_CASE";

/// The paced pool's long-named seat, the one with a seven-day window.
const PACED_LONG_SEAT: &str = "anthropic-northwind-research-team-east (c)";

fn served(case: UiCase) -> browser::CaseServed {
    browser::CaseServed {
        source: CaseSource::open(case, FIXTURE_NOW_MS, LISTEN),
        now_ms: Some(FIXTURE_NOW_MS),
    }
}

fn case_scenario(
    case: UiCase,
    name: &'static str,
    hash: &'static str,
    snippets: &'static [&'static str],
    budget_ms: u64,
) -> Value {
    browser::run_case_scenario(
        &browser::Scenario {
            name,
            hash,
            snippets,
            budget_ms,
        },
        served(case),
    )
    .result
}

fn on_now(case: UiCase) -> Value {
    let snippets: &'static [&'static str] = if case == UiCase::Empty {
        &["window.routectlCaseEmpty = true;", CASES_DRIVER]
    } else {
        &[CASES_DRIVER]
    };
    case_scenario(case, "case-now", "now", snippets, CASE_BUDGET_MS)
}

fn on_accounts(case: UiCase) -> Value {
    case_scenario(
        case,
        "case-accounts",
        "accounts",
        &[CASES_DRIVER],
        CASE_BUDGET_MS,
    )
}

/// The page's `idKey` of `raw`, so a row id can be named from its key.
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

fn rows(out: &Value) -> &Vec<Value> {
    out["rows"].as_array().expect("rows drawn")
}

fn row<'a>(out: &'a Value, name: &str) -> &'a Value {
    rows(out)
        .iter()
        .find(|r| r["name"] == name)
        .unwrap_or_else(|| panic!("no `{name}` row: {out:#}"))
}

fn attention_row<'a>(out: &'a Value, key: &str) -> Option<&'a Value> {
    let id = format!("now-attention-{}", id_key(key));
    out["attention"]
        .as_array()
        .expect("attention rows")
        .iter()
        .find(|r| r["id"] == id.as_str())
}

/// An empty ledger with no subscription seat: Now says no requests yet with
/// the daemon's base URL and that the config has no subscription login, and
/// Accounts lists every configured credential, none of them in a pool.
///
/// Mutation check: return `overviewEmpty()` for an empty ledger in
/// buildOverviewLive -> red (the first-run card and base URL are gone).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_case_empty_shows_no_requests_yet_and_every_credential() {
    let now = on_now(UiCase::Empty);
    let accounts = on_accounts(UiCase::Empty);

    assert_eq!(now["empty_title"], "No requests yet", "{now:#}");
    assert_eq!(now["base_url"], format!("http://{LISTEN}"), "{now:#}");
    assert_eq!(
        now["glance_none"], "No subscription login in this config.",
        "{now:#}"
    );
    assert_eq!(
        now["attention_clear"], "Nothing needs attention now.",
        "{now:#}"
    );
    assert_eq!(accounts["pools"], json!(["Not in a pool"]), "{accounts:#}");
    let names: Vec<&Value> = rows(&accounts).iter().map(|r| &r["name"]).collect();
    assert_eq!(
        names,
        [&json!("anthropic"), &json!("bed"), &json!("compat")]
    );
    for row in rows(&accounts) {
        let traffic = row["traffic"].as_str().unwrap_or("");
        assert!(traffic.ends_with("no traffic today"), "{accounts:#}");
    }
    assert_eq!(accounts["error_cards"], 0, "{accounts:#}");
}

/// One seat: Now shows one pool holding one seat, and Accounts one pool of
/// one, usable, with its windows and its own traffic. No account sits in
/// two pools, so the pools heading carries no hint (the hidden case of the
/// one the fixture's shared seat shows).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_case_one_seat_shows_one_pool_of_one() {
    let now = on_now(UiCase::OneSeat);
    let accounts = on_accounts(UiCase::OneSeat);

    assert_eq!(
        now["glance_pools"],
        json!([{ "name": "Pool main", "seats": ["claude (main)"] }]),
        "{now:#}"
    );
    assert_eq!(accounts["pools"], json!(["main"]), "{accounts:#}");
    assert_eq!(
        accounts["pool_hints"],
        json!(["1 of 1 usable"]),
        "{accounts:#}"
    );
    assert_eq!(accounts["pools_hint"], Value::Null, "{accounts:#}");
    assert_eq!(rows(&accounts).len(), 1, "{accounts:#}");
    let seat = row(&accounts, "claude (main)");
    assert_eq!(seat["login"], "logged in", "{accounts:#}");
    assert_eq!(seat["windows"], 2, "{accounts:#}");
    assert_eq!(seat["requests"], "2", "{accounts:#}");
}

/// Five seats in one pool: five rows under it, and the idle seats each read
/// their own state: a stale reading marked stale, a seat never read saying
/// so, a window not started saying so, and no traffic today in words.
///
/// Mutation check: drop the `meter--stale` class in usageMeter -> red
/// (the stale seat reads fresh).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_case_five_seat_pool_lists_idle_seats_with_their_state() {
    let accounts = on_accounts(UiCase::FiveSeatPool);

    assert_eq!(accounts["pools"], json!(["seats"]), "{accounts:#}");
    assert_eq!(
        accounts["pool_hints"],
        json!(["5 of 5 usable"]),
        "{accounts:#}"
    );
    assert_eq!(rows(&accounts).len(), 5, "{accounts:#}");
    let busy = row(&accounts, "seat-1 (s1)");
    assert_eq!(busy["stale_windows"], 0, "control: {accounts:#}");
    assert_eq!(busy["requests"], "3", "{accounts:#}");
    assert_eq!(
        row(&accounts, "seat-3 (s3)")["stale_windows"],
        1,
        "{accounts:#}"
    );
    assert_eq!(
        row(&accounts, "seat-4 (s4)")["nowin"],
        "no reading since restart",
        "{accounts:#}"
    );
    let unstarted = row(&accounts, "seat-5 (s5)")["resets"].to_string();
    assert!(unstarted.contains("not started"), "{accounts:#}");
    for idle in ["seat-3 (s3)", "seat-4 (s4)", "seat-5 (s5)"] {
        let traffic = row(&accounts, idle)["traffic"].as_str().unwrap_or("");
        assert!(
            traffic.contains("no traffic today"),
            "`{idle}`: {accounts:#}"
        );
    }
}

/// A pool the pace rule ranks on pace alone, two seats tied first, one
/// second and three third, draws no placement line on any seat: the standing tells the
/// reader nothing. Each row still draws its windows (control: the rows are
/// the pool's seats and the `standby` pool's one, drawn in full; in `seats`
/// the long-named seat alone has a 7 day window).
///
/// Mutation check: make acctHeldBack return true -> red (each seat gains a
/// `ranked on usage pace` line).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_case_paced_pool_draws_no_placement_line() {
    let accounts = on_accounts(UiCase::PacedPool);

    assert_eq!(
        accounts["pools"],
        json!(["seats", "standby"]),
        "{accounts:#}"
    );
    assert_eq!(rows(&accounts).len(), 7, "{accounts:#}");
    for row in rows(&accounts) {
        let windows = if row["name"] == PACED_LONG_SEAT || row["name"] == "spare (sp)" {
            2
        } else {
            1
        };
        assert_eq!(row["windows"], windows, "control: {accounts:#}");
        assert_eq!(row["places"], 0, "{accounts:#}");
    }
}

/// In the paced pool only the long-named seat reports a 7 day window, so
/// the table has a `7 days used` column: that seat's cell holds its meter,
/// and the other seats' cells show `-`, spoken as the window they lack,
/// never a meter at zero. Every seat's 5 h cell holds a meter (control).
/// The meter's own label is not shown, the column head says it, but it is
/// still spoken.
///
/// Mutation check: draw `acctWindow(col.sample, ...)` for a missing window
/// in acctWindowCells -> red (the other seats draw a `35%` meter).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_accounts_a_seat_missing_a_window_reads_a_dash() {
    let out = case_scenario(
        UiCase::PacedPool,
        "case-accounts-window-cells",
        "accounts",
        &[CASES_DRIVER],
        CASE_BUDGET_MS,
    );

    assert_eq!(
        out["heads"],
        json!([
            "Seat",
            "5 h used",
            "7 days used",
            "Requests",
            "Estimated cost"
        ]),
        "{out:#}"
    );
    let seats = out["seats"].as_array().expect("seats");
    assert_eq!(seats.len(), 6, "{out:#}");
    for seat in seats {
        let cells = seat["cells"].as_array().expect("cells");
        assert_eq!(cells.len(), 2, "{seat:#}");
        assert_eq!(cells[0]["meter"], true, "control: {seat:#}");
        let name = cells[0]["meter_name"].as_str().unwrap_or("");
        assert!(name.starts_with("5 h "), "the label is spoken: {seat:#}");
        if seat["name"] == PACED_LONG_SEAT {
            assert_eq!(cells[1]["meter"], true, "{seat:#}");
            assert_eq!(cells[1]["pct"], "35%", "{seat:#}");
        } else {
            assert_eq!(cells[1]["meter"], false, "{seat:#}");
            assert_eq!(cells[1]["shown"], "-", "{seat:#}");
            assert_eq!(cells[1]["spoken"], "no window of 7 days", "{seat:#}");
        }
    }
}

/// In the five-seat pool each seat the ranking holds back names why on its
/// own row (little room, a stale reading, no reading), and the seats
/// ranked on pace or on windows not yet started draw no placement line.
///
/// Mutation check: make acctHeldBack test the rank alone -> red (the three
/// held-back seats lose their lines).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_case_five_seat_pool_names_only_the_held_back_seats() {
    let accounts = on_accounts(UiCase::FiveSeatPool);

    let entries = |name: &str| row(&accounts, name)["place_entries"].clone();
    assert_eq!(
        entries("seat-2 (s2)"),
        json!(["rank 3 of 5 in seats - little room left in a usage window"]),
        "{accounts:#}"
    );
    assert_eq!(
        entries("seat-3 (s3)"),
        json!(["rank 4 of 5 in seats - its usage reading is stale"]),
        "{accounts:#}"
    );
    assert_eq!(
        entries("seat-4 (s4)"),
        json!(["rank 4 of 5 in seats - no reading since restart"]),
        "{accounts:#}"
    );
    for routine in ["seat-1 (s1)", "seat-5 (s5)"] {
        assert_eq!(
            row(&accounts, routine)["places"],
            0,
            "`{routine}`: {accounts:#}"
        );
    }
}

/// A logged-out seat: Accounts shows the plain cause and the login fix, and
/// Now lists the daemon's `account_unusable` item for it with the same fix.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_case_logged_out_seat_shows_its_cause_fix_and_item() {
    let now = on_now(UiCase::LoggedOut);
    let accounts = on_accounts(UiCase::LoggedOut);

    let fix = "routectl login anthropic --label b";
    let out = row(&accounts, "seat-b");
    assert_eq!(out["login"], "unusable", "{accounts:#}");
    let cause = out["cause"].as_str().expect("a cause");
    assert!(
        cause.starts_with("Not logged in, for 40 min"),
        "{accounts:#}"
    );
    assert_eq!(out["fix"], fix, "{accounts:#}");
    assert_eq!(row(&accounts, "seat-a")["fix"], Value::Null, "control");
    assert_eq!(
        accounts["pool_hints"],
        json!(["1 of 2 usable"]),
        "{accounts:#}"
    );
    let item = attention_row(&now, "account_unusable:anthropic#b")
        .unwrap_or_else(|| panic!("no account_unusable item: {now:#}"));
    assert_eq!(item["fix"], fix, "{now:#}");
    assert!(
        item["raw"]
            .as_str()
            .unwrap_or("")
            .starts_with("credential_unusable"),
        "{now:#}"
    );
}

/// One account reads the same wherever the page names it: on Now, Accounts,
/// Config and Traffic by seat, and as the subject of its needs-attention item
/// on Now and Doctor. The login label is left out where the entry ends in it,
/// and kept (control) where it says something the entry does not. A label left
/// out is not a missing one, so Config says "no login label" of neither.
///
/// Mutation check: name a seat by `row.provider_entry` in glanceSeat or
/// acctHead, by `m.entry` in poolMembers, a Traffic group by `g.label` in
/// groupName, or an item's account by its bare entry in attention.rs -> red
/// (`anthropic-lab-west` loses its label there).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_case_an_account_reads_the_same_on_every_view() {
    let out = case_scenario(
        UiCase::NamedSeats,
        "case-account-names",
        "now",
        &[CASES_DRIVER],
        DENSE_BUDGET_MS,
    );

    let names = json!([
        "seat-a",
        "anthropic-laboratory",
        "anthropic-lab-west (plant)"
    ]);
    for view in ["now", "accounts", "config"] {
        assert_eq!(out[view], names, "{view}: {out:#}");
    }
    for items in ["now_items", "doctor_items"] {
        assert_eq!(
            out[items],
            json!(["anthropic-laboratory", "anthropic-lab-west (plant)"]),
            "{items}: {out:#}"
        );
    }
    assert_eq!(out["config_no_label"], 0, "{out:#}");
    assert_eq!(
        out["traffic"],
        json!({
            "traffic-groups-kanthropic_23_a": names[0],
            "traffic-groups-kanthropic_23_laboratory": names[1],
            "traffic-groups-kanthropic_23_plant": names[2],
        }),
        "{out:#}"
    );
}

/// The logged-out seat in a pool that still has a usable seat reads amber
/// on both views: the Now glance dot and the Accounts state word and dot.
/// Its usable sibling's dot reads green on both (control: the dots are not
/// one fixed color).
///
/// Mutation check: color an unusable login red regardless of its pool in
/// loginKind -> red (both views turn red, neither is amber).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_case_logged_out_seat_is_amber_on_now_and_accounts() {
    let now = on_now(UiCase::LoggedOut);
    let accounts = on_accounts(UiCase::LoggedOut);
    let dots = now["login_dots"].as_array().expect("login dots");
    let dot_of = |name: &str| {
        dots.iter()
            .find(|d| d["seat"] == name)
            .unwrap_or_else(|| panic!("no `{name}` on Now: {now:#}"))["color"]
            .clone()
    };
    let (warn, ok) = (&now["colors"]["warn"], &now["colors"]["ok"]);

    assert_eq!(dot_of("seat-b"), *warn, "{now:#}");
    assert_eq!(dot_of("seat-a"), *ok, "control: {now:#}");
    let out = row(&accounts, "seat-b");
    assert_eq!(
        out["login_color"], accounts["colors"]["warn"],
        "{accounts:#}"
    );
    assert_eq!(out["dot_color"], accounts["colors"]["warn"], "{accounts:#}");
    assert_eq!(
        row(&accounts, "seat-a")["dot_color"],
        accounts["colors"]["ok"],
        "control: {accounts:#}"
    );
}

/// A usage poll failing for 15 minutes: Now lists the daemon's
/// `usage_poll_failing` item; the one-seat case, the same seat polling
/// cleanly, lists none.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_case_poll_failing_lists_a_usage_poll_failing_item() {
    let now = on_now(UiCase::PollFailing);
    let clean = on_now(UiCase::OneSeat);

    let key = "usage_poll_failing:anthropic#main";
    let item = attention_row(&now, key).unwrap_or_else(|| panic!("no poll item: {now:#}"));
    assert_eq!(item["raw"], "usage_poll_failing (http)", "{now:#}");
    assert!(
        item["cause"]
            .as_str()
            .unwrap_or("")
            .starts_with("Usage poll failing"),
        "{now:#}"
    );
    assert!(attention_row(&clean, key).is_none(), "control: {clean:#}");
}

/// The outage on Now and on Accounts, over the logged-out case: through two
/// failed aggregate rounds the strip keeps the last verdict, dimmed, saying
/// the daemon cannot be reached, every badge that showed a number keeps it
/// dimmed, and the open view keeps its sections. Positive control: the
/// verdict and at least one badge were live before the outage.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_case_outage_keeps_the_last_verdict_and_dims_badges() {
    for view in ["now", "accounts"] {
        let out = case_scenario(
            UiCase::LoggedOut,
            "case-outage",
            view,
            &["window.routectlCaseFailures = 2;", CASES_DRIVER],
            OUTAGE_BUDGET_MS,
        );

        let live = &out["live"];
        assert_eq!(live["strip"]["dimmed"], false, "`{view}`: {out:#}");
        let verdict = live["strip"]["text"].as_str().expect("a verdict");
        assert!(verdict.contains("Not logged in"), "`{view}`: {out:#}");
        let shown: Vec<(&String, &Value)> = live["badges"]
            .as_object()
            .expect("badges")
            .iter()
            .filter(|(_, b)| !b.is_null())
            .collect();
        assert!(!shown.is_empty(), "`{view}` showed no badge: {out:#}");
        let failed = out["failed"].as_array().expect("failed rounds");
        assert_eq!(failed.len(), 2, "`{view}`: {out:#}");
        for (i, seen) in failed.iter().enumerate() {
            assert_eq!(seen["strip"]["text"], verdict, "`{view}` {i}: {out:#}");
            assert_eq!(seen["strip"]["dimmed"], true, "`{view}` {i}: {out:#}");
            let note = seen["strip"]["note"].as_str().unwrap_or("");
            assert!(
                note.contains("the daemon cannot be reached"),
                "`{view}` {i}"
            );
            for (name, before) in &shown {
                let during = &seen["badges"][name.as_str()];
                assert_eq!(during["text"], before["text"], "`{view}` {i} `{name}`");
                assert_eq!(during["dimmed"], true, "`{view}` {i} `{name}`: {out:#}");
            }
            assert_eq!(seen["sections"], live["sections"], "`{view}` {i}: {out:#}");
        }
    }
}

/// The dense case: the page loads and every view, opened by its tab,
/// draws with no error card. Positive control: the populated views carry
/// text, so an empty body does not pass as an error-free one.
///
/// Mutation check: make the models builder throw on a lane with ten or
/// more changed paths in dash_63_view_models.js -> red (`models` draws an
/// `invalid_payload` card).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_case_dense_draws_every_view_without_an_error_card() {
    let out = case_scenario(
        UiCase::Dense,
        "case-every-view",
        "now",
        &[CASES_DRIVER],
        DENSE_BUDGET_MS,
    );

    let views = out["views"].as_array().expect("every view read");
    let tabs: Vec<&Value> = views.iter().map(|v| &v["tab"]).collect();
    assert_eq!(
        tabs,
        ["now", "accounts", "traffic", "models", "config", "doctor"],
        "{out:#}"
    );
    for view in views {
        assert_eq!(view["error_cards"], 0, "{out:#}");
        assert!(view["text_chars"].as_u64().unwrap_or(0) > 200, "{out:#}");
    }
}

/// On the dense case's Accounts, Traffic and Config tables every column
/// head draws in the one muted head color, a number head ("Requests",
/// "Estimated cost", "Rate limit") like a text head beside it, while the figures in
/// the body keep the bright text color. Positive controls: number and text
/// heads are both drawn, and the head and figure colors differ.
///
/// Mutation check: give `th.num` `color: var(--fg)` again -> red (the
/// number heads draw bright).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_case_number_column_heads_are_muted_like_the_others() {
    let out = case_scenario(
        UiCase::Dense,
        "case-table-heads",
        "accounts",
        &[CASES_DRIVER],
        DENSE_BUDGET_MS,
    );

    let (faint, fg) = (&out["faint"], &out["fg"]);
    assert_ne!(faint, fg, "{out:#}");
    let views = out["views"].as_array().expect("views read");
    assert_eq!(views.len(), 3, "{out:#}");
    for view in views {
        let heads = view["heads"].as_array().expect("heads");
        assert!(
            heads.iter().any(|h| h["num"] == true) && heads.iter().any(|h| h["num"] == false),
            "positive control: number and text heads: {view:#}"
        );
        for head in heads {
            assert_eq!(
                &head["color"], faint,
                "a head off the muted color: {head:#}"
            );
        }
        let figures = view["figure_colors"].as_array().expect("figures");
        assert!(!figures.is_empty(), "{view:#}");
        for color in figures {
            assert_eq!(color, fg, "a figure lost its color: {view:#}");
        }
    }
}

/// Where each view draws a config name, by kind: `mono` for the names, and
/// `sans` for the figures and words drawn beside them (a positive control
/// that the face reading can say sans).
const NAME_FACES: [(&str, &str, &str); 22] = [
    ("now", "pool", "mono"),
    ("now", "seat", "mono"),
    ("now", "attention seat", "mono"),
    ("now", "provider", "mono"),
    ("now", "words", "sans"),
    ("accounts", "pool", "mono"),
    ("accounts", "words", "sans"),
    ("accounts", "seat", "mono"),
    ("accounts", "figure", "sans"),
    ("traffic", "model", "mono"),
    ("traffic", "figure", "sans"),
    ("models", "upstream", "mono"),
    ("models", "provider", "mono"),
    ("models", "nickname", "mono"),
    ("models", "words", "sans"),
    ("config", "nickname", "mono"),
    ("config", "provider", "mono"),
    ("config", "upstream", "mono"),
    ("config", "pool", "mono"),
    ("config", "seat", "mono"),
    ("doctor", "seat", "mono"),
    ("doctor", "nickname", "mono"),
];

/// A name the operator typed into the config (a provider entry, a seat, a
/// pool, a model nickname or upstream id) is set in monospace on every view
/// of the dense case, Now, Accounts, Traffic, Models, Config and Doctor,
/// each kind in each place it is drawn, a name inside words ("Pool seats")
/// with its words in the sans; the words and figures beside them stay in
/// the sans ("All providers", "Not in a pool", Doctor's "validation").
/// Positive controls: every place drew at least one name, the sans places
/// read sans, and a pool title read as words around one name.
///
/// Mutation checks: drop `.cfg-name { font-family: var(--font-mono) }` ->
/// red (every wrapped name reads sans, from Now's seats on); author the
/// Config Provider column with `C(` instead of `I(` -> red (config
/// provider); return `attentionText` in `docCheckName` -> red (doctor seat);
/// return `attentionText` in `attentionSubject` -> red (attention seat).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_config_names_are_monospace_on_every_view() {
    let out = case_scenario(
        UiCase::Dense,
        "case-name-faces",
        "now",
        &[CASES_DRIVER],
        DENSE_BUDGET_MS,
    );

    let places = out["places"].as_array().expect("places read");
    let mut wrong = Vec::new();
    for (view, kind, want) in NAME_FACES {
        let place = places
            .iter()
            .find(|p| p["view"] == view && p["kind"] == kind)
            .unwrap_or_else(|| panic!("no {view} {kind} read: {out:#}"));
        let faces = place["faces"].as_array().expect("faces");
        assert!(
            !faces.is_empty(),
            "positive control: {view} drew a {kind}: {place:#}"
        );
        wrong.extend(
            faces
                .iter()
                .filter(|f| f["face"] != want || f.get("words_face").is_some_and(|w| w != "sans"))
                .map(|f| format!("{view} {kind} `{}` is not {want}", f["text"])),
        );
    }
    let config_checks = places
        .iter()
        .find(|p| p["view"] == "doctor" && p["kind"] == "words")
        .expect("the config checks read");
    let words: Vec<&Value> = config_checks["faces"]
        .as_array()
        .expect("faces")
        .iter()
        .filter(|f| f["text"] == "validation")
        .collect();
    assert!(
        !words.is_empty(),
        "a check named in words: {config_checks:#}"
    );
    assert!(
        words.iter().all(|f| f["face"] == "sans"),
        "{config_checks:#}"
    );
    let pools = places
        .iter()
        .find(|p| p["view"] == "now" && p["kind"] == "pool")
        .expect("the Now pools read");
    assert_eq!(
        pools["faces"][0]["name"], "seats",
        "positive control: the name inside its words: {pools:#}"
    );
    assert_eq!(wrong, Vec::<String>::new(), "{out:#}");
}

#[test]
fn the_page_id_key_is_mirrored_for_attention_rows() {
    assert_eq!(
        id_key("account_unusable:anthropic#b"),
        "kaccount_5f_unusable_3a_anthropic_23_b"
    );
    assert!(
        script().contains("'_' + s.charCodeAt(i).toString(16) + '_'"),
        "the page encodes ids as this mirror does"
    );
}

/// Serve one review case to a browser until killed: the released page and
/// the case's payloads at the wall clock, on a loopback port the OS picks.
/// Run it by name with `ROUTECTL_UI_CASE` set. A broad filter such as
/// `handlers::status::page -- --ignored` also matches it, so such a run
/// needs `--skip ui_review_case_server`.
#[test]
#[ignore = "serves a review case until killed; run it by name with ROUTECTL_UI_CASE set"]
fn ui_review_case_server() {
    let token = std::env::var(REVIEW_CASE_ENV).unwrap_or_default();
    let tokens: Vec<&str> = UiCase::ALL.iter().map(|c| c.token()).collect();
    let case = UiCase::from_token(&token)
        .unwrap_or_else(|| panic!("set {REVIEW_CASE_ENV} to one of {tokens:?}"));
    browser::serve_review_case(case);
}
