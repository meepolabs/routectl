// The Doctor view's problem list and its report in a real headless Chrome:
// both groups, the words of every kind, the report's text against the link it
// makes, and the states of a source read on its own. `include!`d into a child
// module of `page::tests` beside `browser`; the scenarios live in
// page_browser_problems_driver.js. Nothing here opens the link: the driver
// catches the click, and the browser resolves no name but the test server's.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use crate::handlers::status::problems::fixture::{empty_panel, populated_panel};

const PROBLEMS_DRIVER: &str = include_str!("page_browser_problems_driver.js");
const PROBLEMS_BUDGET_MS: u64 = 180_000;
/// Every name but the loopback server's fails to resolve.
const NO_OUTSIDE: &str = "--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1";
const FORM_ADDRESS: &str = "https://github.com/meepolabs/routectl/issues/new";
/// The longest link the report makes.
const LINK_LIMIT: u64 = 6000;

pub(super) fn problems_scenario(name: &'static str, hash: &'static str, panel: &Value) -> Value {
    problems_scenario_in(name, hash, panel, &[], 16)
}

fn problems_scenario_in(
    name: &'static str,
    hash: &'static str,
    panel: &Value,
    switches: &[&str],
    font_px: u32,
) -> Value {
    // Inside a script element a `<` could end it.
    let script_safe = panel.to_string().replace('<', "\\u003c");
    let set: &'static str =
        Box::leak(format!("window.routectlProblems = {script_safe};").into_boxed_str());
    let snippets: &'static [&'static str] =
        Box::leak(vec![set, PROBLEMS_DRIVER].into_boxed_slice());
    let switches: Vec<&str> = std::iter::once(NO_OUTSIDE)
        .chain(switches.iter().copied())
        .collect();
    let preferences = json!({ "webkit": { "webprefs": { "default_font_size": font_px } } });
    browser::run_scenario_in_profile(
        &browser::Scenario {
            name,
            hash,
            snippets,
            budget_ms: PROBLEMS_BUDGET_MS,
        },
        &switches,
        &preferences,
    )
    .result
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key]
        .as_str()
        .unwrap_or_else(|| panic!("`{key}` is text: {value:#}"))
}

fn rows<'a>(out: &'a Value, key: &str) -> &'a Vec<Value> {
    out[key]
        .as_array()
        .unwrap_or_else(|| panic!("`{key}` is a list: {out:#}"))
}

/// The populated list: the problems in served order with their plain words,
/// formats, model, count and times, one thing per cell; the known limits
/// closed under them, each with the exact string a maintainer searches for;
/// why a row has no outline, or an older one; and each counter said once.
///
/// Mutation checks: draw the kind for every row -> red (a problem carries a
/// token); open the known limits -> red; drop the outline note -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_problems_lists_both_groups() {
    let out = problems_scenario("problems-list", "doctor", &populated_panel());

    assert_eq!(
        out["titles"],
        json!(["Problems since routectl started"]),
        "{out:#}"
    );
    assert_eq!(out["scope"], SCOPE, "{out:#}");
    assert!(text(&out, "hint").starts_with("Started "), "{out:#}");
    let problems = rows(&out, "problems");
    let words: Vec<&str> = problems.iter().map(|r| text(r, "words")).collect();
    assert_eq!(
        words,
        [
            "Part of the request went missing, and routectl does not know why",
            "routectl could not read the provider's reply",
            "routectl could not write the reply in the client's format",
            "routectl failed with an error of its own",
        ]
    );
    let first = &problems[0];
    for (column, shown) in [
        ("Count", "2"),
        ("Model", "claude-fable-5"),
        ("Client format", "anthropic"),
        ("Provider format", "anthropic-api"),
        ("Reply", "Streamed"),
    ] {
        assert_eq!(first[column], shown, "{first:#}");
    }
    assert_eq!(problems[1]["Model"], "Several were tried");
    assert_eq!(problems[3]["Model"], "None was reached");
    assert_eq!(problems[3]["Provider format"], "None was called");
    assert_eq!(problems[3]["Reply"], "Whole");
    assert!(problems.iter().all(|r| r["kind"].is_null()), "{out:#}");
    assert_eq!(first["note"], Value::Null);
    assert_eq!(
        problems[1]["note"],
        "No reproduction details: the request was larger than 2 MiB."
    );
    assert!(
        text(&problems[2], "note")
            .starts_with("Reproduction details are from an earlier request, "),
        "{out:#}"
    );
    assert!(text(&problems[2], "note").ends_with("the last one was larger than 2 MiB."));

    assert_eq!(out["limits_open"], false);
    assert_eq!(out["limits_summary"], "Known limits 2");
    let limits = rows(&out, "limits");
    assert_eq!(
        limits[0]["kind"],
        "openai-compat/non_custom_tool_unrepresentable"
    );
    assert_eq!(limits[0]["Count"], "3");
    assert_eq!(limits[1]["kind"], "gemini/schema_keyword_unsupported");
    assert_eq!(limits[1]["Model"], "custom model");

    let notes: Vec<&str> = rows(&out, "notes")
        .iter()
        .map(|n| n.as_str().expect("a note"))
        .collect();
    let said = |needle: &str| notes.iter().filter(|n| n.contains(needle)).count();
    assert_eq!(said("a sample of the requests"), 1, "{notes:?}");
    assert_eq!(
        notes.iter().filter(|n| **n == EACH_REPLY).count(),
        1,
        "{notes:?}"
    );
    let removed = "3 older entries were removed to make room.";
    assert_eq!(said(removed), 1, "{notes:?}");
    let undescribed = "For 1 request, no reproduction details could be made.";
    assert_eq!(said(undescribed), 1, "{notes:?}");
}

/// What the section holds, said under its title.
const SCOPE: &str = "Errors of routectl's own. Provider outages, rate limits and refused logins \
                     are not listed here.";

/// What a count of replies routectl could not read means.
const EACH_REPLY: &str = "A reply routectl could not read is counted each time, also when \
                          another model then answered the request.";

/// A list without a reply routectl could not read says nothing of how those
/// are counted.
///
/// Mutation checks: push the note without looking at the rows -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_problems_only_an_unreadable_reply_explains_its_count() {
    let mut panel = populated_panel();
    let rows = panel["data"]["problems"].as_array_mut().expect("rows");
    rows.retain(|row| row["kind"] != "reply_unreadable");
    assert_eq!(rows.len(), 3, "the other kinds stay");

    let out = problems_scenario("problems-list", "doctor", &panel);

    let notes = out["notes"].to_string();
    assert!(notes.contains("a sample of the requests"), "{notes}");
    assert!(!notes.contains(EACH_REPLY), "{notes}");
}

/// Large counts read short in the table and the notes, as on the other views,
/// and exact in the report.
///
/// Mutation checks: put the bare count in the cell or in either note, or the
/// short one in the report -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_problems_large_counts_are_short_in_the_list_and_exact_in_the_report() {
    let mut panel = populated_panel();
    panel["data"]["problems"][0]["count"] = json!(12_345_678);
    panel["data"]["kinds_dropped"] = json!(12_400);
    panel["data"]["outline_failures"] = json!(20_500);

    let out = problems_scenario("problems-reports", "doctor", &panel);

    assert_eq!(rows(&out["list"], "problems")[0]["Count"], "12.3M");
    let notes = out["list"]["notes"].to_string();
    for said in ["12.4K older entries were removed", "For 20.5K requests, no"] {
        assert!(notes.contains(said), "{said}: {notes}");
    }
    let shown = fields(&rows(&out, "rows")[0]["on"], "shown");
    assert!(shown["actual"].contains("count: 12345678 since"));
}

/// A daemon that has seen nothing says so in one calm line, and says nothing
/// of the counters at zero or of the sample. What the section covers stands
/// first, as it does over a list.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_problems_empty_list_is_one_line() {
    let out = problems_scenario("problems-list", "doctor", &empty_panel());

    assert_eq!(out["problems"], Value::Null, "{out:#}");
    let calm = "routectl has seen no errors of its own.";
    assert_eq!(out["notes"], json!([calm]), "{out:#}");
    assert_eq!(out["scope"], SCOPE, "{out:#}");
    assert_eq!(out["limits_summary"], "Known limits 0");
    assert!(!text(&out, "text").contains("dropped"), "{out:#}");
}

/// A row like the fixture's first, of `kind`.
fn row_of_kind(kind: &str) -> Value {
    let mut row = populated_panel()["data"]["problems"][0].clone();
    row["id"] = json!(format!("{kind}:x"));
    row["kind"] = json!(kind);
    row
}

/// Every kind the daemon can list is drawn in words, read from the closed
/// sets themselves; a kind this build does not know is drawn as its token,
/// in the list and in the report, a class named like a member every object
/// has included.
///
/// Mutation checks: look a class up without the own-property test -> red
/// (`constructor`); skip a row without words -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_problems_every_kind_has_words_and_a_new_one_its_token() {
    let unknown = [
        "brand_new",
        "unexplained_change/request/spun",
        "constructor",
    ];
    let kinds = super::problems_words::problem_kinds();
    let losses: Vec<String> = super::problems_words::loss_classes()
        .iter()
        .map(|class| format!("some-lane/{class}"))
        .collect();
    let new_losses = ["gemini/brand_new", "gemini/constructor"];
    let mut panel = populated_panel();
    panel["data"]["problems"] = kinds
        .iter()
        .map(String::as_str)
        .chain(unknown)
        .map(row_of_kind)
        .collect();
    panel["data"]["known_limits"] = losses
        .iter()
        .map(String::as_str)
        .chain(new_losses)
        .map(row_of_kind)
        .collect();

    let out = problems_scenario("problems-list", "doctor", &panel);

    let words = |group: &str| -> Vec<String> {
        let drawn = rows(&out, group).iter();
        drawn.map(|r| text(r, "words").to_owned()).collect()
    };
    let (problems, limits) = (words("problems"), words("limits"));
    assert_eq!(problems.len(), kinds.len() + unknown.len());
    assert_eq!(limits.len(), losses.len() + new_losses.len());
    assert_eq!(problems[kinds.len()..], unknown);
    assert_eq!(limits[losses.len()..], new_losses);
    let known = problems[..kinds.len()]
        .iter()
        .chain(&limits[..losses.len()]);
    for words in known {
        assert!(!words.contains('_') && words.contains(' '), "{words}");
    }
    let distinct: std::collections::BTreeSet<&String> = problems.iter().collect();
    assert_eq!(distinct.len(), problems.len(), "{problems:#?}");
}

/// The shown fields as a map.
fn fields(report: &Value, key: &str) -> BTreeMap<String, String> {
    serde_json::from_value(report[key].clone()).expect("a map of text")
}

/// What is shown is what the link holds, field by field: the link's fields
/// are the shown ones and the form's name, each a field of the bug form, and
/// it goes to the form's address with nothing after it.
fn assert_link_is_the_text(case: &str, report: &Value) {
    let shown = fields(report, "shown");
    let mut sent = fields(report, "sent");
    assert_eq!(
        sent.remove("template").as_deref(),
        Some("bug_report.yml"),
        "{case}"
    );
    assert_eq!(sent, shown, "{case}");
    assert_eq!(
        rows(report, "names").len(),
        shown.len() + 1,
        "{case}: each once"
    );
    assert_eq!(report["address"], FORM_ADDRESS, "{case}");
    assert_eq!(report["hash"], "", "{case}");
    assert!(
        report["length"].as_u64().expect("a length") <= LINK_LIMIT,
        "{case}"
    );
    assert_eq!(report["elements_in_text"], 0, "{case}: text only");
    let form: Vec<String> = super::problems_words::form_fields()
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    for id in shown.keys() {
        assert!(form.contains(id), "{case}: `{id}` is not a field");
    }
}

/// For every row, with the reproduction details on and off, the shown report
/// is the link. The option is there and on only when the row has an outline;
/// off, the outline is in neither and the steps are left to the user, who is
/// told so. The report names the formats, times, model and masked places, and
/// says beside the button that opening the link already sends the text. The
/// row's own words, or the token of a kind without any, stand under the title
/// and outside the text that is sent.
///
/// Mutation checks: build the link from another object than the fields
/// (always with the outline) -> red; drop `actual` from the link -> red;
/// leave the outline in with the option off -> red; keep the first subject ->
/// red; drop the link's description -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_problems_the_report_shown_is_the_link() {
    let mut panel = populated_panel();
    panel["data"]["problems"][1]["kind"] = json!("brand_new");
    let out = problems_scenario("problems-reports", "doctor", &panel);

    let groups = ["problems", "known_limits"];
    let served: Vec<&Value> = groups
        .iter()
        .flat_map(|g| panel["data"][*g].as_array().expect("rows"))
        .collect();
    let reports = rows(&out, "rows");
    assert_eq!(reports.len(), served.len());
    let listed = &out["list"];
    let words: Vec<&Value> = rows(listed, "problems")
        .iter()
        .chain(rows(listed, "limits"))
        .map(|row| &row["words"])
        .collect();
    assert_eq!(words[1], "brand_new");
    let mut with_outline = 0;
    for ((row, report), words) in served.iter().zip(reports).zip(words) {
        let case = text(row, "id");
        let (on, off) = (&report["on"], &report["off"]);
        assert_eq!(&on["subject"], words, "{case}");
        assert_eq!(on["subject_in_text"], false, "{case}");
        let described = json!(["report-warning", "report-names"]);
        assert_eq!(on["described"], described, "{case}");
        assert!(text(on, "warning").contains("in a new tab"), "{case}");
        assert_link_is_the_text(case, on);
        let shown = fields(on, "shown");
        assert_eq!(shown["error"], text(row, "kind"), "{case}");
        assert_eq!(
            shown["version"],
            format!("routectl {}", env!("CARGO_PKG_VERSION"))
        );
        assert!(shown["actual"].contains(text(row, "kind")), "{case}");
        assert!(text(on, "warning").contains("already sends"), "{case}");
        assert!(
            text(on, "names_said").contains("names of settings or fields"),
            "{case}"
        );
        assert_eq!(on["warning_seen"], true, "{case}");
        let left = text(on, "left");
        assert!(left.starts_with("Still to fill in on GitHub:"), "{case}");
        for item in [
            "Setup",
            "What you expected",
            "The output of routectl doctor",
            "The checkbox under Before you submit",
        ] {
            assert!(
                rows(on, "left_items").contains(&json!(item)),
                "{case}: {left}"
            );
        }
        let Some(outline) = row["outline"]["text"].as_str() else {
            assert_eq!(on["option_shown"], false, "{case}");
            assert!(on["why_none"].is_string(), "{case}");
            assert!(!shown.contains_key("steps"), "{case}");
            assert!(text(on, "left").contains("Steps to reproduce"), "{case}");
            continue;
        };
        with_outline += 1;
        assert_eq!(on["option_shown"], true, "{case}");
        assert_eq!(on["option_on"], true, "{case}");
        assert!(shown["steps"].contains(outline), "{case}: {shown:#?}");
        assert!(!text(on, "left").contains("Steps to reproduce"), "{case}");
        assert_link_is_the_text(case, off);
        assert_eq!(off["option_on"], false, "{case}");
        assert!(!fields(off, "shown").contains_key("steps"), "{case}");
        assert!(!text(off, "href").contains("outline"), "{case}");
        assert!(text(off, "left").contains("Steps to reproduce"), "{case}");
    }
    assert!(with_outline >= 3, "positive control: {with_outline}");
    assert_eq!(
        out["opened"],
        json!([]),
        "nothing opens without a click on the link"
    );

    let change = fields(&reports[0]["on"], "shown");
    assert_eq!(change["harness"], "Claude Code 2.1.341");
    for fact in [
        "/messages/*/cache_control",
        "/metadata/*",
        "model: claude-fable-5",
        "count: 2",
        " UTC",
    ] {
        assert!(
            change["actual"].contains(fact),
            "{fact}: {}",
            change["actual"]
        );
    }
    let earlier = fields(&reports[2]["on"], "shown");
    assert!(
        earlier["steps"].contains("an earlier request"),
        "{}",
        earlier["steps"]
    );
    assert!(earlier["steps"].contains("larger than 2 MiB"));
    let fell_back = fields(&reports[1]["on"], "shown");
    assert!(fell_back["actual"].contains("model: several were tried"));
}

/// The first problem of the fixture with `outline` for its text.
fn with_outline(outline: &str) -> Value {
    let mut panel = populated_panel();
    panel["data"]["problems"][0]["outline"]["text"] = json!(outline);
    panel
}

/// The lines between the first fence of `text` and the line that closes it by
/// the CommonMark rule: at most three spaces, then at least as many backticks
/// as opened it and nothing else. And what follows it.
fn fenced(text: &str) -> (String, String) {
    let lines: Vec<&str> = text.split(['\n', '\r']).collect();
    let ticks = |line: &str| line.chars().take_while(|c| *c == '`').count();
    let open = lines
        .iter()
        .position(|l| ticks(l) >= 3)
        .expect("a fence opens");
    let width = ticks(lines[open]);
    let closes = |line: &&str| {
        let indent = line.chars().take_while(|c| *c == ' ').count();
        let rest = line[indent..].trim_end();
        indent <= 3 && ticks(rest) >= width && rest.chars().all(|c| c == '`')
    };
    let end = open
        + 1
        + lines[open + 1..]
            .iter()
            .position(closes)
            .expect("it closes");
    (lines[open + 1..end].join("\n"), lines[end + 1..].join("\n"))
}

/// An outline holding everything that means something in Markdown, HTML or an
/// address reaches the form byte for byte, inside a fence none of its lines
/// closes, and is text on the page. So does a kind, which stands in the same
/// kind of fence; in the error field, where the form adds the fence, it keeps
/// only the characters a kind is made of. So does every other word of the
/// server that stands outside a fence: the version, the system, the client's
/// version and why the last request has no outline.
///
/// Mutation checks: open every fence with three backticks -> red; write the
/// kind into the error field, or any of those words into its own, as it came
/// -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_problems_no_line_closes_the_fence() {
    let outline = "request outline v1\n```\n   `````` \n~~~~\n</pre><script>x</script>\n\
                   <!-- @someone #1 [a](https://x.y/?a=1&b=2#c) ![i](j)\n&expected=no&amp;+%26%0A?#\n\
                   | a | *b* _c_ \\ $d$ :e:\n# h\n- [ ] x\n\"'<>";
    let mut panel = with_outline(outline);
    panel["data"]["problems"][0]["kind"] = json!("odd\n````\n**kind**");
    let odd = |word: &str| format!("{word}\n```\n# @who #1 [a](https://x.y) <b>~&");
    let plain = |word: &str| {
        let kept = |c: char| c.is_ascii_alphanumeric() || "_./-".contains(c);
        let odd = odd(word);
        odd.replace(|c| !kept(c), "?")
    };
    panel["data"]["version"] = json!(odd("v"));
    panel["data"]["os"] = json!(odd("os"));
    panel["data"]["arch"] = json!(odd("arch"));
    panel["data"]["problems"][0]["harness_version"] = json!(odd("client"));
    panel["data"]["problems"][0]["no_outline"] = json!(odd("why"));
    let out = problems_scenario("problems-reports", "doctor", &panel);

    let report = &rows(&out, "rows")[0]["on"];
    assert_link_is_the_text("hostile outline", report);
    let shown = fields(report, "shown");
    let (inside, after) = fenced(&shown["steps"]);
    assert_eq!(inside, outline);
    assert_eq!(after, "");
    let (facts, after) = fenced(&shown["actual"]);
    assert!(facts.contains("odd\n````\n**kind**"), "{facts}");
    assert!(facts.contains("last seen: "), "the whole block: {facts}");
    assert_eq!(after, "");
    assert!(!shown["error"].contains(['`', '~', '\n']), "{shown:#?}");
    assert_eq!(shown["version"], format!("routectl {}", plain("v")));
    assert_eq!(
        shown["system"],
        format!("{}, {}", plain("os"), plain("arch"))
    );
    let harness = format!("Claude Code {}", plain("client"));
    assert_eq!(shown["harness"], harness);
    let lead = shown["steps"].split("\n\n").next().expect("a lead");
    let why = format!("the last one has none ({}).", plain("why"));
    assert!(lead.ends_with(&why), "{lead}");
    assert_eq!(
        out["list"]["code_elements"], 0,
        "text nodes only: {:#}",
        out["list"]
    );
}

/// A report whose link would pass the limit leaves the outline out whole,
/// says so in the text it sends, and offers the steps to copy, fence
/// included. The longest that fits stays in.
///
/// Mutation checks: raise REPORT_LINK_MAX -> red; cut the outline to fit
/// instead -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_problems_a_link_too_long_offers_the_outline_to_copy() {
    let long = format!("request outline v1\n{}", "- text~1-255\n".repeat(400));
    let out = problems_scenario("problems-reports", "doctor", &with_outline(&long));
    let report = &rows(&out, "rows")[0]["on"];

    assert_link_is_the_text("too long", report);
    let steps = &fields(report, "shown")["steps"];
    assert!(steps.contains("too long for the link"), "{steps}");
    assert!(!steps.contains("text~1-255"), "{steps}");
    let copied = text(report, "copy");
    assert_eq!(fenced(copied).0, long.trim_end());
    let paste = json!("Steps to reproduce: paste the copied details");
    assert_eq!(rows(report, "left_items")[0], paste);

    let off = &rows(&out, "rows")[0]["off"];
    assert_link_is_the_text("too long, off", off);
    assert_eq!(off["copy"], Value::Null);
    assert!(!rows(off, "left_items").contains(&paste));
    assert!(rows(off, "left_items").contains(&json!("Steps to reproduce")));
    let base = off["length"].as_u64().expect("a length");
    let room = usize::try_from(LINK_LIMIT - base).expect("fits") - 700;
    let fits = "a".repeat(room);
    let out = problems_scenario("problems-reports", "doctor", &with_outline(&fits));
    let report = &rows(&out, "rows")[0]["on"];
    assert_eq!(report["copy"], Value::Null, "{}", report["length"]);
    assert!(fields(report, "shown")["steps"].contains(&fits));
}

/// Copy says "Copied" when the clipboard took the text and when only the
/// older copy command works; when neither does, the text is selected and the
/// user is told what to press. Ctrl+A on the text selects it alone.
///
/// Mutation check: drop the fallback after a refused write -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_problems_copy_works_without_the_clipboard() {
    let long = "- text~1-255\n".repeat(600);
    let out = problems_scenario("problems-copy", "doctor", &with_outline(&long));

    let copied = text(&out["report"], "copy");
    assert_eq!(out["written"], json!([copied]));
    assert_eq!(out["allowed"]["said"], "Copied.");
    assert_eq!(out["allowed"]["commands"], json!([]));
    assert_eq!(out["refused"]["said"], "Copied.");
    assert_eq!(
        out["refused"]["commands"][0]["name"], "copy",
        "{:#}",
        out["refused"]
    );
    let trimmed = |v: &Value| v.as_str().expect("text").trim_end().to_owned();
    assert_eq!(
        trimmed(&out["refused"]["commands"][0]["selection"]),
        copied.trim_end()
    );
    assert!(
        text(&out["absent"], "said").contains("Ctrl+C"),
        "{:#}",
        out["absent"]
    );
    assert_eq!(trimmed(&out["absent"]["selection"]), copied.trim_end());
    assert_eq!(out["select_all"]["prevented"], true);
    assert_eq!(trimmed(&out["select_all"]["selection"]), copied.trim_end());
}

/// A copy answers only for the text it took: one that settles after the
/// window closed, opened again or drew its text anew says nothing and selects
/// nothing, whether the clipboard took the text or refused it. Control: one
/// that settles while the text still stands says "Copied.", by the older
/// command after a refusal.
///
/// Mutation checks: drop the test of the node -> red (`other_row`,
/// `same_row`, `option`); drop the test of the window -> red (`closed`).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_problems_a_late_copy_leaves_another_report_alone() {
    let long = "- text~1-255\n".repeat(600);
    let mut panel = with_outline(&long);
    panel["data"]["problems"][2]["outline"]["text"] = json!(long);

    let out = problems_scenario("problems-late-copy", "doctor", &panel);

    let cases = rows(&out, "cases");
    assert_eq!(cases.len(), 10, "{out:#}");
    for case in cases {
        let is_kept = case["name"] == "kept";
        let is_refused = case["how"] == "refused";
        assert_eq!(case["long"], true, "{case:#}");
        assert_eq!(
            case["said"],
            if is_kept { "Copied." } else { "" },
            "{case:#}"
        );
        assert_eq!(
            case["commands"],
            u8::from(is_kept && is_refused),
            "{case:#}"
        );
        assert_eq!(case["selected"], is_kept && is_refused, "{case:#}");
    }
}

/// While the list has rows, a row under the model problems says how many since
/// the start and links there: the link leaves the address and the history alone, puts focus
/// on the list's heading clear of the top bar, and a refresh leaves it there.
/// Known limits alone, or a list that is not on the page, draw no row; a list
/// that stopped answering dims it with itself. Nothing else on the page
/// follows the list: the badges, the counts, the banner and Now stay.
///
/// Mutation checks: count the known limits too -> red; draw the row at zero
/// -> red; badge Doctor from this list -> red; leave the focus call out -> red;
/// let the browser follow the link to an address of its own -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_problems_a_row_of_the_report_leads_to_the_list() {
    let out = problems_scenario("problems-pointer", "doctor", &populated_panel());

    let full = &out["full"];
    let four = "routectl's own errors4 entries since start See the list";
    assert_eq!(full["line"], four, "{out:#}");
    assert_eq!(full["source"], "problems");
    assert_eq!(full["stale"], false);
    assert_eq!(out["after_models"], true, "{out:#}");
    assert_eq!(out["link_focused"], true);
    let landed = &out["landed"];
    assert_eq!(landed["text"], "Problems since routectl started", "{out:#}");
    assert_eq!(landed["hash"], out["hash_before"]);
    assert_eq!(landed["history"], out["history_before"]);
    assert!(px(landed, "top") >= px(landed, "bar"), "{landed:#}");
    assert_eq!(out["kept_focus"], landed["id"]);

    let one = "routectl's own errors1 entry since start See the list";
    assert_eq!(out["one"]["line"], one);
    for state in ["limits_only", "unavailable", "malformed"] {
        assert_eq!(out[state]["line"], Value::Null, "{state}: {out:#}");
    }
    assert_eq!(out["stale"]["line"], four);
    assert_eq!(out["stale"]["stale"], true);
    assert!(!rows(&out["now_full"], "subjects").is_empty(), "{out:#}");
    assert_eq!(out["now_limits_only"], out["now_full"]);
    for state in ["one", "limits_only", "stale", "unavailable", "malformed"] {
        assert_eq!(out[state]["elsewhere"], full["elsewhere"], "{state}");
    }
}

/// The open report does not change while its row does, with the option
/// switched or not, nor when the row goes; the click opens that same text in
/// a new tab that learns nothing of this page. Focus then goes to the tab,
/// since its button is gone.
///
/// Mutation checks: read the row again when the option changes -> red; drop the
/// focus call on close -> red (no tab focused once the button is gone).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_problems_the_open_report_is_frozen() {
    let out = problems_scenario("problems-frozen", "doctor", &populated_panel());

    let before = &out["before"];
    assert_eq!(before["open"], true, "{out:#}");
    for later in ["after_change", "after_option", "after_drop"] {
        assert_eq!(&out[later], before, "{later}");
    }
    assert_eq!(
        out["opened"],
        json!([{ "href": before["href"], "target": "_blank", "rel": "noopener noreferrer" }])
    );
    assert_eq!(out["focus_after"], "tab-doctor");
}

/// Opening moves focus into a modal, named dialog and a refresh leaves it
/// there; Close and Escape close it and give focus back to the button.
///
/// Mutation check: open the dialog with `show()` -> red (not modal).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_problems_the_report_holds_and_returns_focus() {
    let out = problems_scenario("problems-focus", "doctor", &populated_panel());

    for flag in [
        "inside",
        "modal",
        "still_inside",
        "closed",
        "back",
        "escape_closed",
        "escape_back",
    ] {
        assert_eq!(out[flag], true, "{flag}: {out:#}");
    }
    assert_eq!(out["focus"], "report-title");
    assert_eq!(out["labelled_by"], "report-title");
    assert_eq!(out["name"], "Report this problem");
    assert_eq!(out["closedby"], Value::Null, "Escape is not turned off");
    let reachable = rows(&out, "focusables");
    for id in ["report-outline", "report-close", "report-go"] {
        assert!(reachable.contains(&json!(id)), "{id}: {out:#}");
    }
    assert_eq!(out["opened"], 0, "{out:#}");
}

/// The list has every state of a source of its own: loading, live,
/// unavailable, another version, malformed, no answer with nothing kept, and
/// no answer with the last list kept and dated. In each the rest of the view
/// and the poll line stay as they were, and nothing speaks of a database.
///
/// Mutation checks: mark every GET source when this read fails -> red (the
/// doctor report goes); show the server's code -> red (`db_`).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_problems_its_states_leave_the_rest_alone() {
    let out = problems_scenario("problems-states", "doctor", &populated_panel());

    assert_eq!(out["loading"]["skeleton"], true, "{out:#}");
    for (state, said) in [
        ("loading", "Loading"),
        ("unavailable", "The problem list did not answer; retrying"),
        ("incompatible", "Incompatible: expected 1, received 2"),
        ("malformed", "invalid_payload"),
        ("dead", "transport failure"),
        ("stale", "Last read at "),
    ] {
        let read = &out[state];
        assert!(text(read, "text").contains(said), "{state}: {read:#}");
        assert_eq!(read["report_drawn"], true, "{state}: {read:#}");
        assert!(text(read, "poll").starts_with("Live"), "{state}: {read:#}");
        assert!(!text(read, "text").contains("db_"), "{state}: {read:#}");
        assert!(
            !text(read, "text").to_lowercase().contains("database"),
            "{state}"
        );
        assert_eq!(read["verdict"], out["live"]["verdict"], "{state}: {read:#}");
    }
    for state in ["live", "recovered", "stale"] {
        assert_eq!(out[state]["rows"], 4, "{state}: {:#}", out[state]);
    }
    for state in ["unavailable", "incompatible", "malformed", "dead"] {
        assert_eq!(out[state]["rows"], Value::Null, "{state}");
    }
    assert_eq!(out["stale"]["stale"], true);
    assert_eq!(out["live"]["stale"], false);
    let notice = &out["stale"]["notice"];
    assert_eq!(notice["opacity"], 1, "the notice is not dimmed: {notice:#}");
    assert!(px(notice, "contrast") >= 4.5, "{notice:#}");
    assert_eq!(out["stale"]["table_opacity"], 0.45, "the list is dimmed");
    assert_eq!(out["live"]["table_opacity"], 1);
    assert_eq!(out["stale"]["sibling_opacity"], 1);
}

/// The list is read only while Doctor is open: never on another view, at once
/// on opening, on with each round, and not again after leaving.
///
/// Mutation check: drop the wanted test from problemsRound -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_problems_is_read_only_on_doctor() {
    let out = problems_scenario("problems-only-on-doctor", "now", &populated_panel());

    assert_eq!(out["on_now"], 0, "{out:#}");
    assert!(out["on_open"].as_u64().expect("a count") >= 1, "{out:#}");
    assert!(out["after_rounds"].as_u64() > out["on_open"].as_u64());
    assert_eq!(out["after_leaving"], out["after_rounds"], "{out:#}");
}

const THEMES: [(&str, bool); 2] = [
    ("--blink-settings=preferredColorScheme=0", true),
    ("--blink-settings=preferredColorScheme=1", false),
];

fn px(b: &Value, key: &str) -> f64 {
    b[key]
        .as_f64()
        .unwrap_or_else(|| panic!("`{key}` in {b:#}"))
}

/// At 720, 1024 and 1440 px and at 1440 px with 200% text, light and dark:
/// the page does not scroll sideways, every Report button is on screen and at
/// least 24 px high, and the open report fits the window, scrolls inside, and
/// keeps its warning and both buttons in view. From 1024 px at default text
/// the tables need no scrollbar, and their fixed column has an edge. The
/// list's heading lands clear of the top bar; the window title and the table
/// show the page's focus outline, the table's outside its box, where no cell
/// covers it. With an outline too long for the link, the notice and Copy
/// stand between the option and the text, in view without scrolling.
///
/// Mutation checks: drop the pinned last column -> red at 720 px; drop the
/// body's `overflow-y` -> red; widen the words to 14rem -> red at 1024 px;
/// put the notice back under the text -> red; drop `scroll-padding-top` ->
/// red; draw the table's outline inside -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_problems_fit_every_window_and_text_size() {
    let mut panel = populated_panel();
    let long = "- text~1-255\n".repeat(600);
    panel["data"]["problems"][2]["outline"]["text"] = json!(long);
    for (width, font_px) in [(720, 16), (1024, 16), (1440, 16), (1440, 32)] {
        for (theme, dark) in THEMES {
            let at = format!("{width} px, {font_px} px text, dark: {dark}");
            let window = format!("--window-size={width},900");
            let out = problems_scenario_in(
                "problems-layout",
                "doctor",
                &panel,
                &[&window, theme],
                font_px,
            );

            assert_eq!(out["inner"]["width"], width, "{at}");
            assert_eq!(out["root_font_px"], f64::from(font_px), "{at}");
            assert_eq!(out["dark"], dark, "{at}");
            assert_eq!(out["page_scrolls_sideways"], false, "{at}");
            let right = f64::from(width);
            for button in rows(&out, "buttons") {
                assert!(px(button, "right") <= right, "{at}: {button:#}");
                assert!(px(button, "height") >= 24.0, "{at}: {button:#}");
            }
            for words in rows(&out, "words") {
                assert!(
                    px(words, "width") >= 9.0 * f64::from(font_px),
                    "{at}: {words:#}"
                );
            }
            for table in rows(&out, "tables") {
                let must_fit = width >= 1024 && font_px == 16;
                assert!(!must_fit || table["scrolls"] == false, "{at}: {table:#}");
                assert_ne!(table["edge"], "none", "{at}");
            }
            for outline in [&out["title_focus"], &out["table_focus"]] {
                let drawn = json!([
                    outline["focused"],
                    outline["width"],
                    outline["style"],
                    outline["is_accent"]
                ]);
                assert_eq!(drawn, json!([true, "2px", "solid", true]), "{at}");
            }
            assert!(px(&out["table_focus"], "offset") >= 0.0, "{at}");
            let heading = &out["heading"];
            assert!(
                px(heading, "top") >= px(heading, "bar"),
                "{at}: {heading:#}"
            );
            assert!(px(heading, "bottom") <= px(&out["inner"], "height"), "{at}");
            assert_long_notice_in_view(&at, &out["long"]);
            let (dialog, height) = (&out["dialog"], px(&out["inner"], "height"));
            assert!(px(dialog, "left") >= 0.0 && px(dialog, "right") <= right);
            assert!(px(dialog, "top") >= 0.0 && px(dialog, "bottom") <= height);
            assert_eq!(out["body_overflow"], "auto", "{at}");
            assert_eq!(out["body_scrolls"], true, "{at}: {out:#}");
            assert_eq!(out["sideways"], false, "{at}: {out:#}");
            assert!(px(&out["body"], "height") >= 150.0, "{at}: {out:#}");
            for part in ["go", "close", "warning", "names"] {
                assert!(
                    px(&out[part], "bottom") <= px(dialog, "bottom")
                        && px(&out[part], "top") >= px(&out["body"], "bottom") - 1.0,
                    "{at}: {part}: {out:#}"
                );
            }
        }
    }
}

/// The notice and Copy stand under the option, above the text, inside the
/// part of the window that shows before any scrolling.
fn assert_long_notice_in_view(at: &str, long: &Value) {
    assert_eq!(long["open"], true, "{at}");
    assert_eq!(long["scrolled"], 0, "{at}");
    assert_eq!(long["sideways"], false, "{at}");
    let (notice, copy) = (&long["notice"], &long["copy"]);
    assert!(
        px(notice, "top") >= px(&long["option"], "bottom"),
        "{at}: {long:#}"
    );
    assert!(
        px(copy, "top") >= px(&long["option"], "bottom"),
        "{at}: {long:#}"
    );
    assert!(
        px(&long["fields"], "top") >= px(copy, "bottom"),
        "{at}: {long:#}"
    );
    assert!(
        px(copy, "bottom") <= px(&long["body"], "bottom"),
        "{at}: {long:#}"
    );
}

/// One client's request through the real handler, over an upstream that
/// answers `reply` as JSON. Returns the status surface that shows its rows.
async fn served_after(
    client: &str,
    body: &Value,
    lost: Option<&'static str>,
    reply: String,
) -> (
    std::sync::Arc<crate::handlers::status::StatusState>,
    tempfile::TempDir,
) {
    use std::sync::Arc;

    use axum::body::{Body, Bytes, to_bytes};
    use axum::http::HeaderMap;
    use routectl_router::wire_check_state::WireCheckParams;
    use routectl_router::{AliasValue, Config, ModelEntry, ProviderEntry};

    use crate::handlers::ingress_handle::ingress_handle;
    use crate::handlers::status::{DaemonMeta, StatusState};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let base = format!("http://{}", listener.local_addr().expect("an address"));
    let app = axum::Router::new().fallback(move || {
        let reply = reply.clone();
        async move {
            let head = [("content-type", "application/json")];
            (head, Body::from(reply))
        }
    });
    let upstream = tokio::spawn(async move { axum::serve(listener, app).await });

    let scratch = tempfile::tempdir().expect("a scratch dir");
    let mut config = Config::default();
    config.retry.max_attempts = 1;
    config.usage.db_path = scratch.path().join("usage.db");
    let key = crate::test_secret::file_ref("k");
    let provider = ProviderEntry::openai_compat(base, key);
    config.providers.insert("p".to_owned(), provider);
    config
        .models
        .insert("m".to_owned(), ModelEntry::new("p", MARKED_MODEL));
    config.aliases = BTreeMap::from([("a".to_owned(), AliasValue::Chain(vec!["m".to_owned()]))]);
    let secrets = Arc::new(routectl_auth::MemoryStore::new());
    let mut router = crate::server::build_router_from_config(Arc::new(config), secrets)
        .await
        .expect("a router")
        .with_wire_check_params(WireCheckParams::sampling_for_tests(u32::MAX, 1));
    if let Some(pointer) = lost {
        router = router.with_wire_tap_drop_for_tests(pointer);
    }
    let router = Arc::new(arc_swap::ArcSwap::from_pointee(router));
    let app = crate::server::AppState::for_test(router);

    let mut headers = HeaderMap::new();
    headers.insert("content-type", "application/json".parse().expect("a value"));
    headers.insert("anthropic-version", "2023-06-01".parse().expect("a value"));
    let bytes = Ok(Bytes::from(body.to_string()));
    let state = Arc::clone(&app);
    let answer = if client == "chat" {
        let adapter = crate::ingress::openai::OpenAiIngress;
        Box::pin(ingress_handle(state, headers, None, bytes, adapter)).await
    } else {
        let adapter = crate::ingress::anthropic::AnthropicIngress;
        Box::pin(ingress_handle(state, headers, None, bytes, adapter)).await
    };
    to_bytes(answer.into_body(), usize::MAX)
        .await
        .expect("a body");
    upstream.abort();
    assert!(!app.problems.snapshot().rows.is_empty(), "{client}: listed");
    let status = StatusState::from_app(&app, None, DaemonMeta::for_test());
    (Arc::new(status), scratch)
}

/// An upstream id that would name an account.
const MARKED_MODEL: &str = "arn:aws:bedrock:us-east-1:918273645546:zq7x";

/// A Messages request that holds the marker everywhere a client writes, and
/// loses its search tool on a Chat upstream.
fn marked_messages(setting: Option<&str>) -> Value {
    let mut body = json!({
        "model": "a", "max_tokens": 64, "system": "zq7x system",
        "metadata": {"user_id": "zq7x", "zq7x key": "zq7x"},
        "tools": [
            {"type": "web_search_20250305", "name": "web_search"},
            {"name": "zq7x_tool", "description": "zq7x", "input_schema": {"type": "object",
                "properties": {"zq7x_property": {"type": "string", "description": "zq7x"}}}}
        ],
        "messages": [
            {"role": "user", "content": "zq7x text"},
            {"role": "assistant", "content": [{"type": "tool_use", "id": "zq7x_id",
                "name": "zq7x_tool", "input": {"zq7x_property": "zq7x argument"}}]},
            {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "zq7x_id",
                "content": "zq7x result"}]}
        ]
    });
    if let Some(name) = setting {
        body[name] = json!("zq7x");
    }
    body
}

/// A marker planted in text, values, tool names, schema properties, metadata
/// keys, arguments, the upstream's model id and its reply goes through the
/// real handler, list, route and page: it is in no answer of the endpoint, on
/// no part of the page and in no link. Control: the plain name of a top-level
/// setting, which the outline shows by design, arrives at each of the three.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_problems_planted_secrets_reach_neither_page_nor_link() {
    const SHOWN: &str = "acme_shown_zq7x";
    let chat = json!({"model": "a", "logit_bias": {"zq7x_key": 1, "kept": 1},
        "messages": [{"role": "user", "content": "zq7x text"}]});
    let healthy = json!({"id": "zq7x", "object": "chat.completion", "created": 1, "model": "zq7x",
        "choices": [{"index": 0, "finish_reason": "stop",
            "message": {"role": "assistant", "content": "zq7x reply"}}],
        "usage": {"prompt_tokens": 3, "completion_tokens": 1, "total_tokens": 4}});
    let unreadable = "{\"id\": \"zq7x\", ".to_owned();
    let limit = "openai-compat/non_custom_tool_unrepresentable";
    let rows = [
        (
            "messages",
            marked_messages(None),
            None,
            unreadable.clone(),
            vec!["reply_unreadable", limit],
            false,
        ),
        (
            "chat",
            chat,
            Some("/logit_bias/zq7x_key"),
            healthy.to_string(),
            vec!["unexplained_change/request/missing"],
            false,
        ),
        (
            "messages",
            marked_messages(Some(SHOWN)),
            None,
            unreadable,
            vec!["reply_unreadable"],
            true,
        ),
    ];
    for (client, body, lost, reply, kinds, is_shown) in rows {
        let runtime = tokio::runtime::Runtime::new().expect("a runtime");
        let (state, _scratch) = runtime.block_on(served_after(client, &body, lost, reply));
        let scenario = browser::Scenario {
            name: "problems-live",
            hash: "doctor",
            snippets: &[PROBLEMS_DRIVER],
            budget_ms: PROBLEMS_BUDGET_MS,
        };
        let (report, ()) = browser::run_live_scenario(&scenario, state, async {});
        let out = report.result;

        let reports = rows_of_kinds(&out, &kinds);
        let mut searched = vec![text(&out, "served"), text(&out, "drawn")];
        for made in &reports {
            assert_link_is_the_text(client, &made["report"]);
            searched.push(text(made, "dialog"));
            searched.push(text(&made["report"], "href"));
        }
        let holding = |needle: &str| searched.iter().filter(|t| t.contains(needle)).count();
        // The endpoint, and each report's text and link.
        let expected = if is_shown { 1 + 2 * reports.len() } else { 0 };
        assert_eq!(holding(SHOWN), expected, "{client}: {out:#}");
        for text in &searched {
            let rest = text.replace(SHOWN, "");
            assert!(!rest.contains("zq7x"), "{client}: {rest}");
            assert!(!rest.contains("918273645546"), "{client}: {rest}");
        }
    }
}

/// Every report of `out`, after checking that `kinds` are among them.
fn rows_of_kinds<'a>(out: &'a Value, kinds: &[&str]) -> Vec<&'a Value> {
    let reports: Vec<&Value> = rows(out, "reports").iter().collect();
    for kind in kinds {
        assert!(
            reports.iter().any(|r| r["kind"] == *kind),
            "{kind}: {out:#}"
        );
    }
    reports
}
