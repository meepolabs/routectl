// The Traffic table in headless Chrome: a dense range fits one screen, a
// sorted table with an opened row keeps both across refreshes, a range change
// is pending before it relabels and keeps the section's height, an opened
// alias row adds up to its group, a missing price shows the server's key, the
// token columns sort by their numbers and fit, and the first load barely
// shifts. `include!`d into a child module of
// `page::tests` beside `browser`; every browser test is `#[ignore]` and runs
// with `cargo test -p routectl-cli page_browser -- --ignored`.

use serde_json::{Value, json};

const TRAFFIC_DRIVER: &str = include_str!("page_browser_traffic_driver.js");

const TRAFFIC_BUDGET_MS: u64 = 40_000;

/// A window whose page viewport is 1440 x 900: headless Chrome keeps 87 px
/// of the window's height for its own frame (the tests assert the viewport).
const SCREEN: &str = "--window-size=1440,987";

/// A scenario that first sets each `window.<name>` of `vars` to its value.
fn traffic_scenario(
    name: &'static str,
    hash: &'static str,
    vars: &[(&str, Value)],
) -> browser::Scenario {
    let set: String = vars
        .iter()
        .map(|(var, value)| format!("window.{var} = {value};\n"))
        .collect();
    let snippets: &'static [&'static str] =
        Box::leak(vec![&*Box::leak(set.into_boxed_str()), TRAFFIC_DRIVER].into_boxed_slice());
    browser::Scenario {
        name,
        hash,
        snippets,
        budget_ms: TRAFFIC_BUDGET_MS,
    }
}

/// The route's own answer to `body` over a ledger seeded with `seeds`,
/// priced and named against `config`, serialized as the page receives it.
pub(super) fn served_answer(
    config: routectl_router::Config,
    seeds: &[crate::handlers::status::query::fixture::Seed<'_>],
    body: &Value,
) -> Value {
    use crate::handlers::status::panel_fixtures::FIXTURE_NOW_MS;
    use crate::handlers::status::query::fixture::{query_answer, seed_ledger};
    let dir = tempfile::tempdir().expect("a temp dir");
    let db_path = dir.path().join("usage.db");
    seed_ledger(&db_path, seeds, FIXTURE_NOW_MS);
    let panel = query_answer(
        &db_path,
        config,
        body.to_string().as_bytes(),
        FIXTURE_NOW_MS,
    )
    .expect("the route takes the body");
    assert!(panel.unavailable.is_none(), "the fixture read succeeds");
    serde_json::to_value(panel).expect("the query panel serializes")
}

/// Fourteen models, each served `n + 1` times by the API-key provider.
fn dense_answer() -> Value {
    let names: Vec<String> = (1..=14).map(|n| format!("model-{n:02}")).collect();
    let ids: Vec<Vec<String>> = names
        .iter()
        .map(|name| {
            (0..=name[6..].parse::<usize>().unwrap())
                .map(|i| format!("{name}-{i}"))
                .collect()
        })
        .collect();
    let seeds: Vec<crate::handlers::status::query::fixture::Seed<'_>> = names
        .iter()
        .zip(&ids)
        .flat_map(|(name, ids)| {
            ids.iter().map(move |id| {
                (
                    id.as_str(),
                    1,
                    "fast",
                    Some(name.as_str()),
                    Some("anthropic"),
                    None,
                    "ok",
                    None,
                )
            })
        })
        .collect();
    served_answer(
        crate::handlers::status::panel_fixtures::fixture_config(),
        &seeds,
        &json!({"window": "today", "group_by": "model"}),
    )
}

/// The shared fixture config plus `top`, a chain whose second step is the
/// alias `mid`, whose expansion also names `top`'s third step.
fn nested_alias_config() -> routectl_router::Config {
    let mut config = crate::handlers::status::panel_fixtures::fixture_config();
    let chain = |steps: &[&str]| {
        routectl_router::AliasValue::Chain(steps.iter().map(|s| (*s).to_owned()).collect())
    };
    config
        .aliases
        .insert("top".into(), chain(&["sonnet", "mid", "glm"]));
    config
        .aliases
        .insert("mid".into(), chain(&["seat-sonnet", "glm"]));
    config
}

/// `top` served on each step, through `mid`, off its chain, and not at all.
const NESTED_SEEDS: [crate::handlers::status::query::fixture::Seed<'static>; 8] = [
    (
        "top-1",
        1,
        "top",
        Some("sonnet"),
        Some("anthropic"),
        None,
        "ok",
        None,
    ),
    (
        "top-2",
        1,
        "top",
        Some("sonnet"),
        Some("anthropic"),
        None,
        "ok",
        None,
    ),
    (
        "top-3",
        2,
        "top",
        Some("seat-sonnet"),
        Some("claude-seat"),
        Some("anthropic#a"),
        "ok",
        None,
    ),
    (
        "top-4",
        2,
        "top",
        Some("glm"),
        Some("compat"),
        None,
        "ok",
        None,
    ),
    (
        "top-5",
        2,
        "top",
        Some("glm"),
        Some("compat"),
        None,
        "ok",
        None,
    ),
    (
        "top-6",
        3,
        "top",
        Some("codex-mini"),
        Some("codex"),
        Some("codex"),
        "ok",
        None,
    ),
    (
        "top-7",
        3,
        "top",
        None,
        None,
        None,
        "client_disconnect",
        None,
    ),
    (
        "top-8",
        3,
        "top",
        None,
        None,
        None,
        "client_disconnect",
        None,
    ),
];

fn nested_alias_answer() -> Value {
    served_answer(
        nested_alias_config(),
        &NESTED_SEEDS,
        &json!({"window": "today", "group_by": "alias"}),
    )
}

fn group<'a>(answer: &'a Value, label: &str) -> &'a Value {
    answer["data"]["groups"]
        .as_array()
        .expect("groups")
        .iter()
        .find(|g| g["label"] == label)
        .unwrap_or_else(|| panic!("a `{label}` group in {answer:#}"))
}

fn detail_run(hash: &'static str, by: &str, answer: Value, label: &str) -> Value {
    browser::run_scenario(&traffic_scenario(
        "traffic-detail",
        hash,
        &[
            ("routectlTrafficAnswers", json!({ by: answer })),
            ("routectlTrafficRow", json!(label)),
            ("routectlTrafficRowKey", json!(format!("k{label}"))),
        ],
    ))
    .result
}

/// The lines of one detail block (`chain` or `prices`) of a `traffic-detail`
/// run.
fn block_lines<'a>(out: &'a Value, block: &str) -> &'a Vec<Value> {
    out["detail"][block]["lines"]
        .as_array()
        .unwrap_or_else(|| panic!("a `{block}` block in {out:#}"))
}

/// The rows of one tally (a No price line, the errors block) as
/// (name, value) pairs, the value empty when the row has none.
fn tally_rows(tally: &Value) -> Vec<(String, String)> {
    tally["rows"]
        .as_array()
        .unwrap_or_else(|| panic!("tally rows in {tally:#}"))
        .iter()
        .map(|r| {
            (
                r["name"].as_str().expect("a row name").to_owned(),
                r["value"].as_str().expect("a row value").to_owned(),
            )
        })
        .collect()
}

/// `rows` as owned (name, value) pairs, for comparing with `tally_rows`.
fn rows_of(rows: &[(&str, &str)]) -> Vec<(String, String)> {
    rows.iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

/// Fourteen groups at 1440 x 900 are fourteen rows of one table, every one
/// inside the first screen, under the nine columns in order.
///
/// Mutation check: give `#traffic-groups tbody tr` a 4rem height -> red
/// (rows fall below the fold).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_traffic_fourteen_groups_fit_one_screen() {
    let answer = dense_answer();
    assert_eq!(answer["data"]["groups"].as_array().map(Vec::len), Some(14));

    let out = browser::run_scenario_with(
        &traffic_scenario(
            "traffic-dense",
            "traffic",
            &[("routectlTrafficAnswers", json!({ "model": answer }))],
        ),
        &[SCREEN],
    )
    .result;

    assert_eq!(out["inner_width"], 1440, "{out:#}");
    assert_eq!(out["inner_height"], 900, "{out:#}");
    assert_eq!(out["rows"], 14, "{out:#}");
    assert_eq!(out["below_fold"], json!([]), "{out:#}");
    assert_eq!(
        out["headers"],
        json!([
            "Details",
            "Group",
            "Requests",
            "Estimated cost",
            "Error rate",
            "Input",
            "Output",
            "Cache read",
            "Cache write",
            "Cache hit"
        ]),
        "{out:#}"
    );
}

/// The table sorted by requests with the `sonnet` row open: across two
/// refreshes whose figures change, the row, its detail and the sort header
/// are the same nodes, the detail stays open, and the order and the address
/// keep the sort.
///
/// Mutation check: make `rowKey` return a fresh key on every call -> red (the
/// opened row's node is replaced).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_traffic_sort_and_an_open_row_survive_refreshes() {
    let report = browser::run_scenario(&traffic_scenario("traffic-kept", "traffic", &[]));

    let result = &report.result;
    let mut obs = vec![&result["baseline"]];
    obs.extend(result["rounds"].as_array().expect("rounds"));
    assert_eq!(obs.len(), 3, "{result:#}");
    for o in &obs {
        for flag in [
            "same_row",
            "same_detail",
            "detail_shown",
            "same_sort_button",
        ] {
            assert_eq!(o[flag], true, "`{flag}`: {o:#}");
        }
        assert_eq!(o["expanded"], "true", "{o:#}");
        assert_eq!(o["aria_sort"], "ascending", "{o:#}");
        assert_eq!(
            o["hash"], "#traffic?sort=traffic-groups.requests.asc",
            "{o:#}"
        );
        let requests: Vec<u64> = o["requests"]
            .as_array()
            .expect("requests")
            .iter()
            .map(|n| n.as_u64().expect("a count"))
            .collect();
        assert!(
            requests.windows(2).all(|w| w[0] <= w[1]),
            "the rows are not ascending: {o:#}"
        );
    }
    for pair in obs.windows(2) {
        assert_ne!(
            pair[0]["figure"], pair[1]["figure"],
            "positive control: the refresh changed the row's figures: {result:#}"
        );
    }
}

/// A range click and a grouping click, each with its answer held: from the
/// click on, until the answer lands, the pane is busy and the section marked
/// pending, it holds no table under the old figures and keeps at least the
/// height it had, the pane draws no status line and the grouping picker
/// stays where it was clicked; then the new table is drawn under the new
/// label.
///
/// Mutation checks: drop the minHeight line in reserveTrafficHeight -> red
/// (the section collapses while pending); draw the status line's "Loading"
/// for a loading source that was live before -> red (the line shows and the
/// picker drops).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_traffic_range_change_is_pending_before_it_relabels() {
    for (click, vars) in [
        ("range", vec![]),
        (
            "grouping",
            vec![("routectlTrafficPendingGroupBy", json!("alias"))],
        ),
    ] {
        let out = browser::run_scenario_with(
            &traffic_scenario("traffic-range-pending", "traffic", &vars),
            &[SCREEN],
        )
        .result;
        assert_pending_until_answered(click, &out);
    }
}

fn assert_pending_until_answered(click: &str, out: &Value) {
    let before = &out["before"];
    assert_eq!(before["table"], true, "{click}: {out:#}");
    assert_eq!(
        before["hint"],
        Value::Null,
        "{click}: no hint repeats the range: {out:#}"
    );
    let height = before["height"].as_f64().expect("a height");
    let picker_top = before["picker_top"].as_f64().expect("a picker top");
    let samples = out["samples"].as_array().expect("samples");
    assert!(
        !samples.is_empty(),
        "{click}: positive control: the click repainted: {out:#}"
    );
    let (settled, pending) = samples.split_last().expect("a settled repaint");
    assert!(
        !pending.is_empty(),
        "{click}: no pending repaint was seen: {out:#}"
    );
    for at in std::iter::once(&out["at_click"]).chain(pending) {
        assert_eq!(at["busy"], "true", "{click}: {at:#} in {out:#}");
        assert_eq!(at["section_pending"], true, "{click}: {at:#}");
        assert_eq!(
            at["table"], false,
            "{click}: old figures under the new selection: {at:#}"
        );
        assert!(
            at["height"].as_f64().expect("a height") >= height - 1.0,
            "{click}: the pending section collapsed from {height}: {at:#}"
        );
        assert_eq!(at["status"], "", "{click}: a status line: {at:#}");
        assert_eq!(
            at["picker_top"].as_f64().expect("a picker top"),
            picker_top,
            "{click}: the grouping picker moved: {at:#}"
        );
    }
    assert_eq!(settled["busy"], Value::Null, "{click}: {out:#}");
    assert_eq!(
        settled["table"], true,
        "{click}: the first repaint that is not pending draws the new table: {out:#}"
    );
    let after = &out["after"];
    assert_eq!(after["busy"], Value::Null, "{click}: {out:#}");
    assert_eq!(after["section_pending"], false, "{click}: {out:#}");
    assert_eq!(after["table"], true, "{click}: {out:#}");
}

/// An opened alias row draws its chain as a block of its own, outside the
/// label:value grid: one line per chain step in chain order, top to bottom,
/// labelled "Step <n>", a step that is another alias reading "via alias
/// mid", then the off-chain and never-dispatched lines, which carry
/// requests here. The step counts plus
/// the two remainders equal the row's requests, all of them sent, all read off
/// the screen.
///
/// Mutation check: drop the `via alias ` prefix in aliasChainBlock -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_traffic_alias_chain_reads_in_order_and_adds_up() {
    let answer = nested_alias_answer();
    let top = group(&answer, "top").clone();
    let steps = top["steps"].as_array().expect("server steps").clone();
    assert_eq!(steps.len(), 3, "{top:#}");
    assert_eq!(steps[1]["kind"], "alias", "{top:#}");
    assert!(
        steps[1]["requests"].as_i64().unwrap_or(0) > 0
            && top["off_chain"].as_i64().unwrap_or(0) > 0
            && top["not_dispatched"].as_i64().unwrap_or(0) > 0,
        "positive control: the nested step and both remainders carry requests: {top:#}"
    );

    let out = detail_run("traffic?group=alias", "alias", answer, "top");

    let chain = &out["detail"]["chain"];
    assert_eq!(chain["head"], "Alias chain", "{out:#}");
    assert_eq!(chain["in_grid"], false, "{out:#}");
    let lines = block_lines(&out, "chain");
    let labels: Vec<&str> = lines
        .iter()
        .map(|l| l["label"].as_str().expect("a line label"))
        .collect();
    assert_eq!(
        labels,
        [
            "Step 1",
            "Step 2",
            "Step 3",
            "off chain",
            "no provider recorded"
        ],
        "{out:#}"
    );
    let names: Vec<&str> = lines[..3]
        .iter()
        .map(|l| l["name"].as_str().expect("a step name"))
        .collect();
    assert_eq!(names, ["sonnet", "via alias mid", "glm"], "{out:#}");
    let tops: Vec<f64> = lines
        .iter()
        .map(|l| l["top"].as_f64().expect("a line top"))
        .collect();
    assert!(
        tops.windows(2).all(|w| w[1] > w[0]),
        "each line sits below the one before it: {out:#}"
    );
    for (shown, served) in lines.iter().zip(&steps) {
        assert_eq!(shown["req"], served["requests"], "{out:#}");
    }
    assert_eq!(lines[3]["req"], top["off_chain"], "{out:#}");
    assert_eq!(lines[4]["req"], top["not_dispatched"], "{out:#}");
    let on_screen: i64 = lines
        .iter()
        .map(|l| l["req"].as_i64().expect("a count"))
        .sum();
    assert_eq!(on_screen, out["requests"].as_i64().unwrap(), "{out:#}");
    assert!(
        out["detail"]["pairs"]
            .as_array()
            .expect("pairs")
            .iter()
            .all(|p| !p["term"].as_str().unwrap_or("").starts_with("step")),
        "no chain step is left in the label:value grid: {out:#}"
    );
}

/// `top` with sent and never-sent requests on one step, off its chain and with
/// no provider recorded; `mid` with nothing sent.
fn never_sent_alias_answer() -> Value {
    let rows = [
        ("top-1", "top", Some(("sonnet", "anthropic")), "ok"),
        ("top-2", "top", Some(("sonnet", "anthropic")), "ok"),
        (
            "top-3",
            "top",
            Some(("sonnet", "anthropic")),
            "gate_blocked",
        ),
        (
            "top-4",
            "top",
            Some(("sonnet", "anthropic")),
            "gate_blocked",
        ),
        ("top-5", "top", Some(("glm", "compat")), "upstream_error"),
        ("top-6", "top", Some(("codex-mini", "codex")), "ok"),
        (
            "top-7",
            "top",
            Some(("codex-mini", "codex")),
            "gate_blocked",
        ),
        ("top-8", "top", None, "client_disconnect"),
        ("top-9", "top", None, "gate_blocked"),
        ("top-10", "top", None, "gate_blocked"),
        ("mid-1", "mid", Some(("glm", "compat")), "gate_blocked"),
        ("mid-2", "mid", None, "gate_blocked"),
    ];
    let seeds = rows.map(|(id, alias, served, outcome)| {
        (
            id,
            1,
            alias,
            served.map(|(model, _)| model),
            served.map(|(_, provider)| provider),
            None,
            outcome,
            None,
        )
    });
    served_answer(
        nested_alias_config(),
        &seeds,
        &json!({"window": "today", "group_by": "alias"}),
    )
}

/// The alias chain of an opened row counts the requests that were sent, and
/// its shares are of those; the ones never sent are in the row's Requests and
/// under "Not in error rate". With none sent, each step reads `0 req` and no
/// share.
///
/// Mutation check: total the shares over `g.metrics.requests` in
/// aliasChainBlock -> red (20% for 40%).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_traffic_the_alias_chain_counts_sent_requests_only() {
    type Line = (&'static str, i64, Option<&'static str>);
    let answer = never_sent_alias_answer();
    let cases: [(&str, i64, &str, &[Line]); 2] = [
        (
            "top",
            10,
            "5",
            &[
                ("Step 1", 2, Some("40%")),
                ("Step 2", 1, Some("20%")),
                ("Step 3", 0, Some("0%")),
                ("off chain", 1, Some("20%")),
                ("no provider recorded", 1, Some("20%")),
            ],
        ),
        ("mid", 2, "2", &[("Step 1", 0, None), ("Step 2", 0, None)]),
    ];
    for (label, requests, not_sent, want) in cases {
        let out = detail_run("traffic?group=alias", "alias", answer.clone(), label);

        let lines: Vec<(&str, i64, Option<&str>)> = block_lines(&out, "chain")
            .iter()
            .map(|l| {
                (
                    l["label"].as_str().expect("a line label"),
                    l["req"].as_i64().expect("a count"),
                    l["share"].as_str(),
                )
            })
            .collect();
        assert_eq!(lines, want, "{label}: {out:#}");
        assert_eq!(out["requests"], requests, "{label}: {out:#}");
        let ended = tally_rows(&out["detail"]["ended"]);
        assert_eq!(
            ended[0],
            ("Not sent".to_owned(), not_sent.to_owned()),
            "{label}: {out:#}"
        );
        let sent: i64 = lines.iter().map(|(_, n, _)| n).sum();
        let not_sent: i64 = not_sent.parse().expect("a count");
        assert_eq!(sent + not_sent, requests, "{label}: {out:#}");
    }
}

/// Every label of an alias chain, the longest remainder included, stays on one
/// line and clear of its value, and every value starts at one x, at every
/// supported size.
///
/// Mutation check: `--col-chain-step` back at 6.5rem -> red (the last label
/// wraps).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_traffic_alias_chain_labels_keep_one_line_and_one_column() {
    let answer = nested_alias_answer();
    for setup in &WIDTH_SETUPS {
        let preferences =
            json!({ "webkit": { "webprefs": { "default_font_size": setup.font_px } } });
        let out = browser::run_scenario_in_profile(
            &traffic_scenario(
                "traffic-observe",
                "traffic?group=alias",
                &[
                    ("routectlTrafficAnswers", json!({ "alias": answer })),
                    ("routectlTrafficOpen", json!([id_key("top")])),
                ],
            ),
            &[setup.window],
            &preferences,
        )
        .result;

        let lines = out["details"][id_key("top")]["chain"]["lines"]
            .as_array()
            .expect("chain lines");
        assert_eq!(lines.len(), 5, "{}: {out:#}", setup.name);
        let height =
            |l: &Value| box_edge(&l["label_box"], "bottom") - box_edge(&l["label_box"], "top");
        for line in lines {
            let at = format!("{} at {}", line["label"], setup.name);
            assert!(
                (height(line) - height(&lines[0])).abs() < 1.0,
                "{at}: {line:#}"
            );
            assert!(
                box_edge(&line["value_box"], "left") >= box_edge(&line["label_box"], "right"),
                "{at}: {line:#}"
            );
            assert!(
                (box_edge(&line["value_box"], "left") - box_edge(&lines[0]["value_box"], "left"))
                    .abs()
                    < 1.0,
                "{at}: {line:#}"
            );
        }
    }
}

/// The shared fixture config plus `wide`, a chain whose first step is the
/// glob alias key `son*` and whose second names the plain alias `mid`.
fn glob_alias_config() -> routectl_router::Config {
    let mut config = nested_alias_config();
    let chain = |steps: &[&str]| {
        routectl_router::AliasValue::Chain(steps.iter().map(|s| (*s).to_owned()).collect())
    };
    config.aliases.insert("son*".into(), chain(&["sonnet"]));
    config
        .aliases
        .insert("wide".into(), chain(&["son*", "mid", "codex-mini"]));
    config
}

/// A glob alias step says what its trailing `*` matches, beside its name; a
/// plain alias step and a model step carry no such hint.
///
/// Mutation check: globStepHint returning null always -> red (the `son*`
/// step has no hint); its trailing-`*` test dropped -> red (`via alias mid`
/// carries one).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_traffic_a_glob_alias_step_explains_its_star() {
    let seeds: Vec<crate::handlers::status::query::fixture::Seed<'_>> = [
        ("wide-1", "sonnet", "anthropic", None),
        ("wide-2", "glm", "compat", None),
        ("wide-3", "codex-mini", "codex", Some("codex")),
    ]
    .into_iter()
    .map(|(id, model, provider, seat)| {
        (id, 1, "wide", Some(model), Some(provider), seat, "ok", None)
    })
    .collect();
    let answer = served_answer(
        glob_alias_config(),
        &seeds,
        &json!({"window": "today", "group_by": "alias"}),
    );
    let wide = group(&answer, "wide");
    let kinds: Vec<&str> = wide["steps"]
        .as_array()
        .expect("server steps")
        .iter()
        .map(|s| s["kind"].as_str().expect("a kind"))
        .collect();
    assert_eq!(kinds, ["alias", "alias", "model"], "{wide:#}");

    let out = detail_run("traffic?group=alias", "alias", answer, "wide");

    let lines = block_lines(&out, "chain");
    let named: Vec<(&str, &Value)> = lines[..3]
        .iter()
        .map(|l| (l["name"].as_str().expect("a step name"), &l["hint"]))
        .collect();
    assert_eq!(
        named,
        [
            (
                "via alias son*",
                &json!("(matches any model name starting with son)")
            ),
            ("via alias mid", &Value::Null),
            ("codex-mini", &Value::Null),
        ],
        "{out:#}"
    );
}

/// Every error class the page names, each with its own count, so the
/// errors value is a list long enough to wrap.
fn every_error_class() -> Value {
    json!({
        "rate-limited": 11, "auth": 10, "bad-request": 9, "content-policy": 8,
        "context-window": 7, "server-error": 6, "timeout": 5, "network-error": 4,
        "overloaded": 3, "feature-unsupported": 2, "refused-reply": 1,
        "unclassified": 1,
    })
}

/// Every label:value pair of an opened row reads the same way: its value
/// starts beside its label, on the label's first line, and the errors
/// block's rows start beside the block's label the same way, at 720 and
/// 1440 px.
///
/// Mutation checks: drop the `.deflist .def` grid rule -> red (each value
/// drops under its label); drop the `.dpanel-block` grid -> red (the error
/// rows drop under `Errors`).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_traffic_every_detail_value_sits_beside_its_label() {
    let answer = dense_with(&[(
        "model-01",
        json!({
            "cache_write_present": 1,
            "cache_write_tokens": 2_000_000,
            "cache_write_unknown_tokens": 1_234_567,
            "errors": 67,
            "errors_by_class": every_error_class(),
        }),
    )]);

    for width in ["--window-size=1440,987", "--window-size=720,987"] {
        let out = browser::run_scenario_with(
            &traffic_scenario(
                "traffic-observe",
                "traffic",
                &[
                    ("routectlTrafficAnswers", json!({ "model": answer.clone() })),
                    ("routectlTrafficOpen", json!([id_key("model-01")])),
                ],
            ),
            &[width],
        )
        .result;

        let detail = &out["details"][id_key("model-01")];
        let pairs = detail["pairs"]
            .as_array()
            .unwrap_or_else(|| panic!("pairs in {out:#}"));
        assert_eq!(pairs.len(), 7, "{width}: {out:#}");
        let f = |b: &Value, k: &str| b[k].as_f64().expect("a box edge");
        let errors = &detail["errors"];
        assert_eq!(errors["head"], "Errors", "{width}: {out:#}");
        assert!(
            f(&errors["body_box"], "left") >= f(&errors["label_box"], "right"),
            "{width}: the error rows start left of their label's end: {errors:#}"
        );
        assert!(
            (f(&errors["body_box"], "top") - f(&errors["label_box"], "top")).abs() < 4.0,
            "{width}: the error rows do not start on their label's line: {errors:#}"
        );
        for pair in pairs {
            let (term, value) = (&pair["term_box"], &pair["value_box"]);
            assert!(
                f(value, "left") >= f(term, "right"),
                "{width}: `{}` value starts left of its label's end: {pair:#}",
                pair["term"]
            );
            assert!(
                (f(value, "top") - f(term, "top")).abs() < 4.0,
                "{width}: `{}` value does not start on its label's line: {pair:#}",
                pair["term"]
            );
        }
    }
}

/// One window size and default text size a chain-layout check runs at.
struct ChainSetup {
    name: &'static str,
    window: &'static str,
    font_px: u32,
}

const CHAIN_SETUPS: [ChainSetup; 3] = [
    ChainSetup {
        name: "1440 px, default text",
        window: "--window-size=1440,987",
        font_px: 16,
    },
    ChainSetup {
        name: "720 px, default text",
        window: "--window-size=720,987",
        font_px: 16,
    },
    ChainSetup {
        name: "1440 px, 200% text",
        window: "--window-size=1440,987",
        font_px: 32,
    },
];

/// The `traffic-detail` run of `label`'s alias row at `setup`. Positive
/// control: the page ran at the setup's text size.
fn chain_detail_at(setup: &ChainSetup, answer: &Value, label: &str) -> Value {
    let preferences = json!({ "webkit": { "webprefs": { "default_font_size": setup.font_px } } });
    let out = browser::run_scenario_in_profile(
        &traffic_scenario(
            "traffic-detail",
            "traffic?group=alias",
            &[
                ("routectlTrafficAnswers", json!({ "alias": answer })),
                ("routectlTrafficRow", json!(label)),
                ("routectlTrafficRowKey", json!(format!("k{label}"))),
            ],
        ),
        &[setup.window],
        &preferences,
    )
    .result;
    assert_eq!(
        out["root_font_px"].as_f64(),
        Some(f64::from(setup.font_px)),
        "{}: {out:#}",
        setup.name
    );
    out
}

/// The `wide` alias group over a long glob step, served at today's range.
fn long_glob_answer() -> Value {
    let mut config = glob_alias_config();
    let chain = |steps: &[&str]| {
        routectl_router::AliasValue::Chain(steps.iter().map(|s| (*s).to_owned()).collect())
    };
    config
        .aliases
        .insert("claude-sonnet-long-family*".into(), chain(&["sonnet"]));
    config.aliases.insert(
        "wide".into(),
        chain(&["claude-sonnet-long-family*", "mid", "codex-mini"]),
    );
    let seeds: Vec<crate::handlers::status::query::fixture::Seed<'_>> = [
        ("wide-1", "sonnet", "anthropic", None),
        ("wide-2", "glm", "compat", None),
        ("wide-3", "codex-mini", "codex", Some("codex")),
    ]
    .into_iter()
    .map(|(id, model, provider, seat)| {
        (id, 1, "wide", Some(model), Some(provider), seat, "ok", None)
    })
    .collect();
    served_answer(
        config,
        &seeds,
        &json!({"window": "today", "group_by": "alias"}),
    )
}

fn box_edge(b: &Value, k: &str) -> f64 {
    b[k].as_f64().expect("a box edge")
}

/// A chain line reads like a label:value pair: at 720 and at 1440, and at
/// 1440 with the text doubled, a glob step whose hint is long enough to
/// wrap keeps its name, its hint and its count beside its label, wrapping
/// inside the value column, never under the label. The value's first line
/// starts above the label's middle: the sans label and the monospace name
/// sit on one baseline with tops apart by their fonts' ascents, and a part
/// on the next line starts below the label's bottom. Positive control: at
/// 720 the glob step's value really spans more than one line.
///
/// Mutation check: give `.traffic-step` `display: flex; flex-wrap: wrap`
/// again with the parts as its own children (chainLine appending them to
/// the line, not to `.traffic-stepvalue`) -> red at 720 (the hint or the
/// count starts under `Step 1`).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_traffic_every_chain_step_value_sits_beside_its_label() {
    let answer = long_glob_answer();

    for setup in &CHAIN_SETUPS {
        let at = setup.name;
        let out = chain_detail_at(setup, &answer, "wide");

        let lines = block_lines(&out, "chain");
        let glob = &lines[0];
        assert_eq!(
            glob["hint"], "(matches any model name starting with claude-sonnet-long-family)",
            "{at}: {out:#}"
        );
        if setup.window.contains("720") {
            let parts = &glob["part_boxes"];
            assert!(
                box_edge(&parts["count"], "top") > box_edge(&parts["name"], "top") + 4.0,
                "positive control: the glob step's value wraps at 720: {glob:#}"
            );
        }
        for line in lines {
            let label = &line["label_box"];
            let parts = line["part_boxes"].as_object().expect("part boxes");
            let mut first_top = f64::INFINITY;
            for (part, part_box) in parts.iter().filter(|(_, b)| !b.is_null()) {
                assert!(
                    box_edge(part_box, "left") >= box_edge(label, "right"),
                    "{at}: `{}` {part} starts left of its label's end: {line:#}",
                    line["label"]
                );
                first_top = first_top.min(box_edge(part_box, "top"));
            }
            let label_middle = f64::midpoint(box_edge(label, "top"), box_edge(label, "bottom"));
            assert!(
                first_top < label_middle,
                "{at}: `{}` value does not start on its label's line: {line:#}",
                line["label"]
            );
        }
    }
}

/// The off-chain and never-dispatched lines show only when they hold a
/// request: with both at zero the chain is its steps alone, which still add
/// up to the row (the shown case is the chain test above).
///
/// Mutation check: drop the `num0(g.off_chain) > 0` test in aliasChainBlock
/// -> red (an `off chain` line at 0 req).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_traffic_zero_chain_tails_draw_no_line() {
    let mut answer = nested_alias_answer();
    let groups = answer["data"]["groups"].as_array_mut().expect("groups");
    let top = groups
        .iter_mut()
        .find(|g| g["label"] == "top")
        .expect("a `top` group");
    let tails =
        top["off_chain"].as_i64().unwrap_or(0) + top["not_dispatched"].as_i64().unwrap_or(0);
    let first = top["steps"][0]["requests"].as_i64().expect("step requests");
    top["steps"][0]["requests"] = json!(first + tails);
    top["off_chain"] = json!(0);
    top["not_dispatched"] = json!(0);

    let out = detail_run("traffic?group=alias", "alias", answer, "top");

    let lines = block_lines(&out, "chain");
    let labels: Vec<&str> = lines
        .iter()
        .map(|l| l["label"].as_str().expect("a line label"))
        .collect();
    assert_eq!(labels, ["Step 1", "Step 2", "Step 3"], "{out:#}");
    let on_screen: i64 = lines
        .iter()
        .map(|l| l["req"].as_i64().expect("a count"))
        .sum();
    assert_eq!(on_screen, out["requests"].as_i64().unwrap(), "{out:#}");
}

/// An alias that resolves to no chain draws one unlabeled line saying so,
/// and that message takes the whole line rather than the label column: at
/// 720 and at 1440, and at 1440 with the text doubled, its value starts at
/// the line's left edge and ends at its right edge. Positive control: the
/// line has no label and reads the no-chain message.
///
/// Mutation check: drop the `.traffic-stepvalue:only-child` rule -> red
/// (the message stops a column gap short of the line's end).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_traffic_a_chainless_alias_message_spans_its_line() {
    let mut answer = long_glob_answer();
    let groups = answer["data"]["groups"].as_array_mut().expect("groups");
    let wide = groups
        .iter_mut()
        .find(|g| g["label"] == "wide")
        .expect("a `wide` group");
    let stepped: i64 = wide["steps"]
        .as_array()
        .expect("server steps")
        .iter()
        .map(|s| s["requests"].as_i64().expect("step requests"))
        .sum();
    wide["off_chain"] = json!(wide["off_chain"].as_i64().unwrap_or(0) + stepped);
    wide["steps"] = json!([]);

    for setup in &CHAIN_SETUPS {
        let at = setup.name;
        let out = chain_detail_at(setup, &answer, "wide");

        let message = &block_lines(&out, "chain")[0];
        assert_eq!(message["label"], Value::Null, "{at}: {message:#}");
        assert_eq!(
            message["name"], "this name resolves to no configured chain",
            "{at}: {message:#}"
        );
        let (line, value) = (&message["line_box"], &message["value_box"]);
        for edge in ["left", "right"] {
            assert!(
                (box_edge(value, edge) - box_edge(line, edge)).abs() < 1.0,
                "{at}: the message's {edge} edge is not the line's: {message:#}"
            );
        }
    }
}

/// A share above zero that rounds to no whole percent reads "<1", in a chain
/// line and in the cache-write statement; a share that rounds to one or more
/// keeps its number.
///
/// Mutation check: make shareText return `String(Math.round(pct))` -> red
/// (both read "0").
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_traffic_a_share_that_rounds_to_nothing_reads_under_one_percent() {
    let mut answer = nested_alias_answer();
    let groups = answer["data"]["groups"].as_array_mut().expect("groups");
    let top = groups
        .iter_mut()
        .find(|g| g["label"] == "top")
        .expect("a `top` group");
    top["metrics"]["requests"] = json!(1000);
    for (step, n) in top["steps"]
        .as_array_mut()
        .expect("steps")
        .iter_mut()
        .zip([992, 3, 2])
    {
        step["requests"] = json!(n);
    }
    top["off_chain"] = json!(1);
    top["not_dispatched"] = json!(2);
    top["metrics"]["cache_write_present"] = json!(1);
    top["metrics"]["cache_write_tokens"] = json!(100_000);
    top["metrics"]["cache_write_unknown_tokens"] = json!(300);
    answer["data"]["totals"]["requests"] = json!(1000);

    let out = detail_run("traffic?group=alias", "alias", answer, "top");

    let shares: Vec<&str> = block_lines(&out, "chain")
        .iter()
        .map(|l| l["share"].as_str().expect("a share"))
        .collect();
    assert_eq!(shares, ["99%", "<1%", "<1%", "<1%", "<1%"], "{out:#}");
    let write = out["detail"]["pairs"]
        .as_array()
        .expect("pairs")
        .iter()
        .find(|p| p["term"] == "Cache write")
        .expect("a cache write pair");
    assert!(
        write["text"]
            .as_str()
            .is_some_and(|t| t.ends_with("300 of unknown lifetime (<1%)")),
        "{out:#}"
    );
}

/// An opened row groups its missing prices per model in a block of their
/// own: one line per model in the server's order, naming each missing
/// dimension, and the pricing table shown is the one the server's
/// `config_key` text names, once per table.
///
/// Mutation check: draw `'models.' + p.model` in place of the table read
/// off `p.config_key` -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_traffic_missing_prices_group_per_model_with_the_server_keys() {
    let answer = nested_alias_answer();
    let prices = group(&answer, "top")["metrics"]["missing_prices"]
        .as_array()
        .expect("missing prices")
        .clone();
    let mut models: Vec<&str> = Vec::new();
    for p in &prices {
        let model = p["model"].as_str().expect("a model");
        if models.last() != Some(&model) {
            models.push(model);
        }
    }
    assert!(
        prices.iter().any(|p| p["config_key"].is_string()) && models.len() < prices.len(),
        "positive control: a keyed price is missing and one model misses two: {prices:#?}"
    );

    let out = detail_run("traffic?group=alias", "alias", answer, "top");

    assert_eq!(out["detail"]["prices"]["head"], "No price", "{out:#}");
    assert_eq!(out["detail"]["prices"]["in_grid"], false, "{out:#}");
    let lines = block_lines(&out, "prices");
    let shown_models: Vec<&str> = lines
        .iter()
        .map(|l| l["name"].as_str().expect("a model name"))
        .collect();
    assert_eq!(shown_models, models, "{out:#}");
    for (line, model) in lines.iter().zip(&models) {
        let own: Vec<&Value> = prices.iter().filter(|p| p["model"] == *model).collect();
        let names: Vec<String> = tally_rows(line)
            .into_iter()
            .map(|(name, _)| name.to_lowercase())
            .collect();
        for p in &own {
            let dim = p["dimension"].as_str().expect("a dimension");
            assert!(
                names.iter().any(|n| n == dim),
                "`{dim}` missing from {line:#}"
            );
        }
        let mut served_tables: Vec<String> = Vec::new();
        for key in own.iter().filter_map(|p| p["config_key"].as_str()) {
            let model = key.split_once(".pricing.").map_or(key, |(table, _)| table);
            let table = format!("[{model}.pricing]");
            if !served_tables.contains(&table) {
                served_tables.push(table);
            }
        }
        let shown_keys: Vec<&str> = line["keys"]
            .as_array()
            .expect("keys")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert_eq!(shown_keys, served_tables, "{line:#}");
    }
}

/// After a tall table and then a grouping answered with no traffic, a
/// grouping whose answer is held does not keep the old table's height: while
/// the pane is busy the pending section is its loading card, well short of
/// the table. Positive control: the table was taller than the empty section.
///
/// Mutation check: keep the last table's height when the section settles
/// without a table (drop the `: 0` reset in reserveTrafficHeight) -> red
/// (the pending section is as tall as the table).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_traffic_a_held_selection_after_an_empty_answer_reserves_no_old_table() {
    let empty = served_answer(
        crate::handlers::status::panel_fixtures::fixture_config(),
        &[],
        &json!({"window": "today", "group_by": "alias"}),
    );
    let out = browser::run_scenario_with(
        &traffic_scenario(
            "traffic-reserve-after-empty",
            "traffic",
            &[(
                "routectlTrafficAnswers",
                json!({ "model": dense_answer(), "alias": empty }),
            )],
        ),
        &[SCREEN],
    )
    .result;

    let height = |at: &Value| at["height"].as_f64().expect("a height");
    let table = height(&out["table"]);
    let settled_empty = height(&out["empty"]);
    assert_eq!(out["table"]["table"], true, "{out:#}");
    assert!(
        table > settled_empty + 100.0,
        "positive control: the table is taller than the empty section: {out:#}"
    );
    let pending = out["pending"].as_array().expect("pending repaints");
    assert!(!pending.is_empty(), "no pending repaint was seen: {out:#}");
    for at in std::iter::once(&out["at_click"]).chain(pending) {
        assert_eq!(at["busy"], "true", "{at:#} in {out:#}");
        assert!(
            height(at) + 100.0 < table,
            "the pending section kept the old table's height {table}: {at:#}"
        );
    }
}

/// The first load of Traffic over fourteen groups shifts its layout by under
/// 0.1. Positive
/// control: the same load with a 700 px block under the section from the
/// first paint, pushed down when the table lands as the old routing
/// sections were, scores at or above the limit.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_traffic_first_load_barely_shifts() {
    let dense = dense_answer();
    let run = |plant: bool| {
        let out = browser::run_scenario_with(
            &traffic_scenario(
                "traffic-layout-shift",
                "traffic",
                &[
                    ("routectlTrafficAnswers", json!({ "model": dense })),
                    ("routectlTrafficPlant", json!(plant)),
                ],
            ),
            &[SCREEN],
        )
        .result;
        out["first_load"].as_f64().expect("a shift score")
    };

    let first = run(false);
    let planted = run(true);

    assert!(
        first < 0.1,
        "first-load layout shift {first} (planted {planted})"
    );
    assert!(
        planted >= 0.1,
        "positive control: a planted push scored {planted}"
    );
}

/// The page writes no configuration key itself: every key it shows is the
/// server's text. Positive control: the scan finds a planted one.
#[test]
fn the_page_builds_no_models_config_key() {
    let builds_key = |src: &str| {
        strip_js_comments(src).contains("'models.") || strip_js_comments(src).contains("\"models.")
    };

    assert!(!builds_key(&script()), "the page spells a `models.` key");
    assert!(builds_key("var k = 'models.' + nick;"));
}

/// The token `var ALIAS_STEP_KIND = '<token>';` declares.
fn alias_step_kind() -> String {
    let script = script();
    let needle = "var ALIAS_STEP_KIND = '";
    let start = script
        .find(needle)
        .expect("the page declares ALIAS_STEP_KIND")
        + needle.len();
    let len = script[start..].find('\'').expect("the token is closed");
    script[start..start + len].to_owned()
}

/// The step fields the page reads are the keys an alias group serializes,
/// and a non-alias group carries none of them.
#[test]
fn the_alias_step_fields_are_the_served_group_keys() {
    let answer = nested_alias_answer();
    let top = group(&answer, "top");
    let mut group_keys: Vec<String> = string_array("ALIAS_GROUP_LISTS");
    group_keys.extend(string_array("ALIAS_GROUP_COUNTS"));
    let step = &top["steps"][0];
    let mut step_keys: Vec<String> = string_array("ALIAS_STEP_TEXT");
    step_keys.extend(string_array("ALIAS_STEP_COUNTS"));

    for key in &group_keys {
        assert!(
            top.get(key).is_some(),
            "`{key}` is not on an alias group: {top:#}"
        );
    }
    let mut served_step: Vec<&String> = step.as_object().expect("a step").keys().collect();
    served_step.sort();
    let mut declared: Vec<&String> = step_keys.iter().collect();
    declared.sort();
    assert_eq!(served_step, declared);
    assert!(
        top["steps"]
            .as_array()
            .expect("steps")
            .iter()
            .any(|s| s["kind"] == alias_step_kind().as_str()),
        "ALIAS_STEP_KIND is the token a nested step carries: {top:#}"
    );
    let model_group = &served_answer(
        crate::handlers::status::panel_fixtures::fixture_config(),
        &NESTED_SEEDS,
        &json!({"window": "today", "group_by": "model"}),
    )["data"]["groups"][0];
    for key in &group_keys {
        assert!(model_group.get(key).is_none(), "{model_group:#}");
    }
}

/// The name field the page reads is a key of every seat group, with a name on
/// one and null on another, and no model group carries it.
#[test]
fn the_seat_name_field_is_a_served_seat_group_key() {
    use crate::handlers::status::query::fixture::populated_query_panel;
    let groups_by = |dim| {
        let panel = serde_json::to_value(populated_query_panel(dim, None)).expect("it serializes");
        panel["data"]["groups"].as_array().expect("groups").clone()
    };
    let seats = groups_by(routectl_usage::GroupDim::Seat);
    let models = groups_by(routectl_usage::GroupDim::Model);
    let declared = string_array("SEAT_GROUP_NULLABLE_TEXT");

    assert!(!declared.is_empty() && !models.is_empty());
    for key in &declared {
        let values: Vec<&Value> = seats.iter().filter_map(|g| g.get(key)).collect();
        assert_eq!(values.len(), seats.len(), "`{key}`: {seats:#?}");
        assert!(values.iter().any(|v| v.is_string()), "`{key}`: {seats:#?}");
        assert!(values.iter().any(|v| v.is_null()), "`{key}`: {seats:#?}");
        assert!(models.iter().all(|g| g.get(key).is_none()), "{models:#?}");
    }
}

/// The dense answer with each named group's metrics overwritten by `set`.
fn dense_with(set: &[(&str, Value)]) -> Value {
    let mut answer = dense_answer();
    let groups = answer["data"]["groups"].as_array_mut().expect("groups");
    for (label, metrics) in set {
        let g = groups
            .iter_mut()
            .find(|g| g["label"] == *label)
            .unwrap_or_else(|| panic!("a `{label}` group"));
        for (k, v) in metrics.as_object().expect("metric fields") {
            g["metrics"][k] = v.clone();
        }
    }
    answer
}

/// The page's idKey: `k`, then each ASCII letter or digit as itself and any
/// other character as `_<hex code>_`.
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

fn observe(hash: &'static str, answer: Value, open: &[&str]) -> Value {
    let keys: Vec<String> = open.iter().map(|l| id_key(l)).collect();
    browser::run_scenario(&traffic_scenario(
        "traffic-observe",
        hash,
        &[
            ("routectlTrafficAnswers", json!({ "model": answer })),
            ("routectlTrafficOpen", json!(keys)),
        ],
    ))
    .result
}

fn row<'a>(out: &'a Value, label: &str) -> &'a Value {
    out["rows"]
        .as_array()
        .expect("rows")
        .iter()
        .find(|r| r["label"] == label)
        .unwrap_or_else(|| panic!("a `{label}` row in {out:#}"))
}

use super::browser_tiles::{
    COST_LABEL, COST_METHOD, NOT_SENT_MEANING, assert_boxes_unmoved, assert_cost_figure,
    assert_hint_beside, assert_hint_on_focus, assert_no_old_cost_mark, assert_not_sent_label,
    cost_fields, cost_rows,
};

/// Each Traffic row draws its cost as one estimated figure in one cost
/// column, by the same table of rows the Now tile is checked against: every
/// credential source's estimate added up, a faint dash when nothing was
/// priced, and the gap on hover, never a word in place of the figure. No
/// star or note is left in the card, the opened rows' hidden text included.
///
/// Mutation checks: estimatedCost summing `cost_usd` and
/// `equivalent_cost_usd` -> red (configured credential only); a star
/// appended to the figure -> red; leftOutText dropped -> red (the unknown-lifetime title).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_traffic_cost_is_one_estimated_figure_per_row() {
    let rows = cost_rows();
    let labels: Vec<String> = (1..=rows.len()).map(|n| format!("model-{n:02}")).collect();
    let set: Vec<(&str, Value)> = labels
        .iter()
        .zip(&rows)
        .map(|(label, row)| (label.as_str(), row.metrics.clone()))
        .collect();

    let out = observe("traffic", dense_with(&set), &[]);

    for (label, cost_row) in labels.iter().zip(&rows) {
        assert_cost_figure(&row(&out, label)["cost"], cost_row, label);
    }
    assert_no_old_cost_mark(&out["old_marks"], "every row");
    for r in out["rows"].as_array().expect("rows") {
        let cell = r["cost_cell"].as_str().expect("a cost cell");
        for word in ["partial", "subscription", "unpriced"] {
            assert!(!cell.contains(word), "`{word}` in {r:#}");
        }
    }
}

/// A sortable column head with a hint hands it to a pointer (the head's
/// title), to a screen reader (the button's own title, its description, the
/// name staying the label) and to the keyboard: focus on the button shows it
/// beside the head, inside the window, with nothing moving. Error rate,
/// Estimated cost and Cache hit have one. Control: every other head has none
/// and shows none.
///
/// Mutation checks: drop the setHint call in headerCell -> red; drop the
/// focusin listener in initHints -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_traffic_a_head_with_a_hint_shows_it_on_keyboard_focus() {
    let hints = [
        (
            "errors",
            "Error rate",
            "errors over successes plus errors; disconnected, cancelled and not sent requests are left out",
        ),
        ("cost", COST_LABEL, COST_METHOD),
        (
            "cache",
            "Cache hit",
            "Reported hits and misses, weighted by prompt tokens.",
        ),
    ];
    for setup in &WIDTH_SETUPS {
        let preferences =
            json!({ "webkit": { "webprefs": { "default_font_size": setup.font_px } } });
        let out = browser::run_scenario_in_profile(
            &traffic_scenario(
                "traffic-head-hints",
                "traffic",
                &[("routectlTrafficAnswers", json!({ "model": dense_answer() }))],
            ),
            &[setup.window],
            &preferences,
        )
        .result;
        assert_eq!(
            out["root_font_px"].as_f64(),
            Some(f64::from(setup.font_px)),
            "{out:#}"
        );
        let heads = out["heads"].as_object().expect("heads");
        assert_eq!(heads.len(), 9, "{out:#}");
        for (id, head) in heads {
            let at = format!("{id} at {}", setup.name);
            let Some((_, label, hint)) = hints.iter().find(|(want, _, _)| want == id) else {
                assert_eq!(head["title"], Value::Null, "{at}: {head:#}");
                assert_eq!(head["trigger_title"], Value::Null, "{at}: {head:#}");
                assert_eq!(head["hint"]["focus_visible"], true, "{at}: {head:#}");
                assert_eq!(head["hint"]["shown"], false, "{at}: {head:#}");
                continue;
            };
            assert_eq!(head["shown"], *label, "{at}: {head:#}");
            assert_eq!(head["name"], *label, "{at}: {head:#}");
            assert_eq!(head["title"], *hint, "{at}: {head:#}");
            assert_eq!(head["trigger_title"], *hint, "{at}: {head:#}");
            assert_hint_on_focus(&head["hint"], hint, &at);
        }
    }
}

/// A shown hint stays beside its head when a refresh finds the head lower on
/// the page, and goes with it when an answer with no rows takes the table
/// away.
///
/// Mutation check: drop the syncHint call in morphPanel -> red (the hint
/// stays where the head was).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_traffic_a_hint_follows_its_head_and_goes_with_it() {
    let mut empty = dense_answer();
    empty["data"]["groups"] = json!([]);
    let out = browser::run_scenario(&traffic_scenario(
        "traffic-hint-follows",
        "traffic",
        &[(
            "routectlTrafficAnswers",
            json!({ "model": [dense_answer(), dense_answer(), empty] }),
        )],
    ))
    .result;

    let px = |at: &str, key: &str| out[at][key].as_f64().expect("a length");
    for at in ["first", "pushed"] {
        assert_eq!(out[at]["open"], true, "{at}: {out:#}");
    }
    assert!(
        px("pushed", "head_top") > px("first", "head_top") + 50.0,
        "positive control: the head moved: {out:#}"
    );
    assert!(
        (px("pushed", "gap") - px("first", "gap")).abs() <= 1.0,
        "the hint left its head: {out:#}"
    );
    assert_eq!(out["open_after"], false, "{out:#}");
}

/// Sorting by cost orders by the figure shown: a row whose configured
/// credential's part is the smallest but whose managed login's part makes its
/// figure the largest sorts last ascending and first descending, and a row with no figure sorts last
/// both ways.
///
/// Mutation check: the cost column sorting by the configured credential's
/// part alone -> red (`model-01` sorts first ascending).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_traffic_sorting_by_cost_orders_by_the_shown_figure() {
    let fields = |configured: Option<f64>, managed: Option<f64>| {
        cost_fields(
            &[
                ("configured_credential", configured),
                ("managed_login", managed),
            ],
            &[],
            0,
        )
    };
    let mut set: Vec<(String, Value)> = (1..=14)
        .map(|n| (format!("model-{n:02}"), fields(Some(f64::from(n)), None)))
        .collect();
    set[0].1 = fields(Some(0.01), Some(500.0));
    set[1].1 = fields(None, None);
    let set: Vec<(&str, Value)> = set.iter().map(|(l, m)| (l.as_str(), m.clone())).collect();
    let order = |hash: &'static str| -> Vec<String> {
        observe(hash, dense_with(&set), &[])["rows"]
            .as_array()
            .expect("rows")
            .iter()
            .map(|r| r["label"].as_str().expect("a label").to_owned())
            .collect()
    };

    let asc = order("traffic?sort=traffic-groups.cost.asc");
    let desc = order("traffic?sort=traffic-groups.cost.desc");

    assert_eq!(asc.first().map(String::as_str), Some("model-03"), "{asc:?}");
    assert_eq!(&asc[asc.len() - 2..], ["model-01", "model-02"], "{asc:?}");
    assert_eq!(&desc[..2], ["model-01", "model-14"], "{desc:?}");
    assert_eq!(
        desc.last().map(String::as_str),
        Some("model-02"),
        "{desc:?}"
    );
}

/// An address saved while the API-price column existed still opens Traffic
/// sorted: `sort=traffic-groups.equivalent.<dir>` reads as the cost column
/// in the same direction, and the address is rewritten to say so.
///
/// Mutation check: RETIRED_SORT_COLUMNS emptied -> red (the address drops
/// the sort).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_traffic_a_saved_api_price_sort_falls_back_to_cost() {
    let out = observe(
        "traffic?sort=traffic-groups.equivalent.desc",
        dense_answer(),
        &[],
    );

    assert_eq!(
        out["hash"], "#traffic?sort=traffic-groups.cost.desc",
        "{out:#}"
    );
    let cost_title = out["titles"]
        .as_array()
        .expect("titles")
        .iter()
        .any(|t| t[0] == COST_LABEL);
    assert!(cost_title, "{out:#}");
}

/// Written cache tokens of unknown lifetime are named, with their count, on
/// the cost figure's hover alone: the opened row draws no sentence about
/// them, and its No price block leaves that dimension out while it still
/// lists any other. A row with no such writes keeps the dimension listed
/// (with no "no configuration key" value on its row); another unkeyed
/// dimension keeps that value (control).
///
/// Mutation checks: trafficMissingPrices returning `m.missing_prices` ->
/// red (model-01 draws a No price block); the dimension test dropped from
/// `isUnkeyed` in missingPriceLine -> red (model-04's row).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_traffic_unknown_lifetime_writes_are_named_on_the_cost_hover() {
    let unknown = crate::commands::usage::UNKNOWN_LIFETIME_LABEL;
    let gap = |dims: &[(&str, Option<&str>)]| -> Value {
        dims.iter()
            .map(|(dim, key)| json!({"model": "opus", "dimension": dim, "config_key": key}))
            .collect()
    };
    let writes = |unknown_tokens: i64, missing: Value| {
        json!({
            "credential_sources": {
                "managed_login": {"requests": 1, "estimated_cost_usd": 3.5}
            },
            "cache_write_present": 1,
            "cache_write_tokens": 16_017,
            "cache_write_unknown_tokens": unknown_tokens,
            "missing_prices": missing,
        })
    };
    let answer = dense_with(&[
        ("model-01", writes(1_234_567, gap(&[(unknown, None)]))),
        (
            "model-02",
            writes(
                1,
                gap(&[
                    (unknown, None),
                    ("output", Some("models.opus.pricing.output_per_mtok")),
                ]),
            ),
        ),
        ("model-03", writes(0, gap(&[("input", None)]))),
        ("model-04", writes(0, gap(&[(unknown, None)]))),
    ]);

    let out = observe(
        "traffic",
        answer,
        &["model-01", "model-02", "model-03", "model-04"],
    );

    let title = |label: &str| row(&out, label)["cost"]["title"].clone();
    assert_eq!(
        title("model-01"),
        "leaves out 1.2M cache-write tokens of unknown lifetime (no price)",
        "{out:#}"
    );
    assert_eq!(
        title("model-02"),
        "leaves out 1 cache-write token of unknown lifetime and opus requests (no price)",
        "{out:#}"
    );
    let detail = |label: &str| out["details"][id_key(label)].clone();
    let price_rows = |label: &str| -> Vec<(String, Vec<(String, String)>)> {
        detail(label)["prices"]["lines"]
            .as_array()
            .map(|lines| {
                lines
                    .iter()
                    .map(|l| {
                        (
                            l["name"].as_str().expect("a model").to_owned(),
                            tally_rows(l),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    let one_model = |rows: &[(&str, &str)]| vec![("opus".to_owned(), rows_of(rows))];
    for label in ["model-01", "model-02"] {
        let d = detail(label);
        let text = d.to_string();
        assert!(
            !text.contains("have no price") && !text.contains("has no price"),
            "{label}: {d:#}"
        );
    }
    assert_eq!(detail("model-01")["prices"], Value::Null, "{out:#}");
    assert_eq!(
        price_rows("model-02"),
        one_model(&[("Output", ""), ("Set in", "[models.opus.pricing]")]),
        "{out:#}"
    );
    assert_eq!(
        price_rows("model-03"),
        one_model(&[("Input", "no configuration key")]),
        "control: another unkeyed dimension says so on its row: {out:#}"
    );
    let unknown_row = format!("C{}", &unknown[1..]);
    assert_eq!(
        price_rows("model-04"),
        one_model(&[(unknown_row.as_str(), "")]),
        "{out:#}"
    );
    assert_eq!(
        title("model-04"),
        "leaves out opus requests (no price)",
        "{out:#}"
    );
}

/// A No price group names a model's missing dimensions one per row in the
/// order a price table lists them, then the one pricing table the server's
/// keys sit in, on a row of its own.
///
/// Mutation checks: dimensionRank returning 0 -> red (the server's order,
/// cache read first); pricingTables returning each key whole -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_traffic_a_no_price_line_names_its_pricing_table_once() {
    let key = |field: &str| json!(format!("models.pt-codex-sol.pricing.{field}"));
    let missing = json!([
        {"model": "pt-codex-sol", "dimension": "cache read", "config_key": key("cache_read_per_mtok")},
        {"model": "pt-codex-sol", "dimension": "input", "config_key": key("input_per_mtok")},
        {"model": "pt-codex-sol", "dimension": "output", "config_key": key("output_per_mtok")},
    ]);
    let answer = dense_with(&[("model-01", json!({"missing_prices": missing}))]);

    let out = observe("traffic", answer, &["model-01"]);

    let lines = out["details"][id_key("model-01")]["prices"]["lines"]
        .as_array()
        .expect("a No price block")
        .clone();
    assert_eq!(
        out["details"][id_key("model-01")]["prices"]["head"],
        "No price"
    );
    assert_eq!(lines.len(), 1, "{out:#}");
    assert_eq!(lines[0]["name"], "pt-codex-sol", "{out:#}");
    assert_eq!(
        tally_rows(&lines[0]),
        rows_of(&[
            ("Input", ""),
            ("Output", ""),
            ("Cache read", ""),
            ("Set in", "[models.pt-codex-sol.pricing]"),
        ]),
        "{out:#}"
    );
    assert_eq!(
        lines[0]["keys"],
        json!(["[models.pt-codex-sol.pricing]"]),
        "{out:#}"
    );
}

/// An error rate is a plain figure at every share of a group's successes and
/// failures:
/// no state class and neither the degraded nor the broken color, from one
/// error in a thousand to every request failing; a zero is faint. Positive
/// control: the degraded and broken colors differ from the text color, so
/// a rate drawn in either would show.
///
/// Mutation check: add `traffic-rate--degraded` with `color: var(--warn)`
/// to the figure in errorRateFigure -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_traffic_error_rate_is_a_plain_figure_at_every_share() {
    let rate = |errors: i64| json!({"requests": 1000, "ok": 1000 - errors, "errors": errors});
    let cases: [(&str, i64, &str); 6] = [
        ("model-01", 0, "0%"),
        ("model-02", 1, "0.1%"),
        ("model-03", 49, "4.9%"),
        ("model-04", 50, "5.0%"),
        ("model-05", 500, "50.0%"),
        ("model-06", 1000, "100.0%"),
    ];
    let set: Vec<(&str, Value)> = cases.iter().map(|c| (c.0, rate(c.1))).collect();

    let out = observe("traffic", dense_with(&set), &[]);

    let colors = &out["colors"];
    assert_ne!(colors["warn"], colors["fg"], "{colors:#}");
    assert_ne!(colors["neg"], colors["fg"], "{colors:#}");
    for (label, _, text) in cases {
        let r = row(&out, label);
        assert_eq!(r["rate"], text, "`{label}`: {r:#}");
        assert_eq!(r["rate_class"], json!([]), "`{label}`: {r:#}");
        assert_ne!(r["rate_color"], colors["neg"], "`{label}`: {r:#}");
        assert_ne!(r["rate_color"], colors["warn"], "`{label}`: {r:#}");
    }
}

/// One group of the outcomes ledger: its label and how many of its requests
/// ended each way. The first `undispatched` of the `disconnected` left before
/// a model was picked, so they are listed under the name they asked for.
struct OutcomeGroup {
    label: &'static str,
    ok: usize,
    errors: usize,
    disconnected: usize,
    undispatched: usize,
    cancelled: usize,
    not_sent: usize,
    rate: &'static str,
}

impl OutcomeGroup {
    fn requests(&self) -> usize {
        self.ok + self.errors + self.disconnected + self.cancelled + self.not_sent
    }

    /// The lines a closed row draws under its Requests figure.
    fn ended_lines(&self) -> Vec<String> {
        [
            (self.not_sent, "not sent"),
            (self.disconnected, "disconnected"),
            (self.cancelled, "cancelled"),
        ]
        .into_iter()
        .filter(|(n, _)| *n > 0)
        .map(|(n, word)| format!("{n} {word}"))
        .collect()
    }

    /// The rows an opened row lists under "Not in error rate".
    fn ended_rows(&self) -> Vec<(String, String)> {
        [
            ("Not sent", self.not_sent),
            ("Client disconnected", self.disconnected),
            ("Cancelled", self.cancelled),
        ]
        .into_iter()
        .filter(|(_, n)| *n > 0)
        .map(|(name, n)| (name.to_owned(), n.to_string()))
        .collect()
    }
}

/// `busy` is `steady` with cancellations, disconnects, some of them before a
/// model was picked, and requests never sent added. `lone` has one failure and
/// nothing else that settled. The last three groups hold no success and no
/// failure: all of `abandoned` left before a model was picked, and none of
/// `held` was sent.
const OUTCOME_GROUPS: [OutcomeGroup; 8] = [
    OutcomeGroup {
        label: "clean",
        ok: 8,
        errors: 0,
        disconnected: 0,
        undispatched: 0,
        cancelled: 0,
        not_sent: 0,
        rate: "0%",
    },
    OutcomeGroup {
        label: "steady",
        ok: 9,
        errors: 1,
        disconnected: 0,
        undispatched: 0,
        cancelled: 0,
        not_sent: 0,
        rate: "10.0%",
    },
    OutcomeGroup {
        label: "busy",
        ok: 9,
        errors: 1,
        disconnected: 11,
        undispatched: 4,
        cancelled: 10,
        not_sent: 13,
        rate: "10.0%",
    },
    OutcomeGroup {
        label: "failing",
        ok: 1,
        errors: 3,
        disconnected: 0,
        undispatched: 0,
        cancelled: 1,
        not_sent: 2,
        rate: "75.0%",
    },
    OutcomeGroup {
        label: "lone",
        ok: 0,
        errors: 1,
        disconnected: 0,
        undispatched: 0,
        cancelled: 2,
        not_sent: 0,
        rate: "100.0%",
    },
    OutcomeGroup {
        label: "withdrawn",
        ok: 0,
        errors: 0,
        disconnected: 0,
        undispatched: 0,
        cancelled: 3,
        not_sent: 0,
        rate: "-",
    },
    OutcomeGroup {
        label: "abandoned",
        ok: 0,
        errors: 0,
        disconnected: 2,
        undispatched: 2,
        cancelled: 0,
        not_sent: 0,
        rate: "-",
    },
    OutcomeGroup {
        label: "held",
        ok: 0,
        errors: 0,
        disconnected: 0,
        undispatched: 0,
        cancelled: 0,
        not_sent: 4,
        rate: "-",
    },
];

/// Hours each group's rows are spread over: long enough that the all-time
/// read is cut into slices.
const OUTCOME_SPREAD_HOURS: usize = 28 * 24;

/// The shortest span the query reads in slices.
const SLICED_SPAN_MS: i64 = 7 * 86_400_000;

/// The all-time answer by model over a ledger holding `OUTCOME_GROUPS`.
fn outcomes_answer() -> Value {
    outcomes_answer_of(&OUTCOME_GROUPS)
}

/// The all-time answer by model over a ledger holding `groups`.
fn outcomes_answer_of(groups: &[OutcomeGroup]) -> Value {
    let rows: Vec<(String, i64, &OutcomeGroup, &str, bool)> = groups
        .iter()
        .flat_map(|g| {
            let outcomes = [
                ("ok", true, g.ok),
                ("upstream_error", true, g.errors),
                ("client_disconnect", false, g.undispatched),
                ("client_disconnect", true, g.disconnected - g.undispatched),
                ("cancelled", true, g.cancelled),
                ("gate_blocked", true, g.not_sent),
            ];
            outcomes
                .into_iter()
                .flat_map(|(outcome, has_model, n)| std::iter::repeat_n((outcome, has_model), n))
                .enumerate()
                .map(move |(i, (outcome, has_model))| {
                    let hours_ago = 1 + i * OUTCOME_SPREAD_HOURS / g.requests();
                    let id = format!("{}-{i}", g.label);
                    let hours_ago = i64::try_from(hours_ago).expect("hours");
                    (id, hours_ago, g, outcome, has_model)
                })
        })
        .collect();
    let seeds: Vec<crate::handlers::status::query::fixture::Seed<'_>> = rows
        .iter()
        .map(|(id, hours_ago, g, outcome, has_model)| {
            (
                id.as_str(),
                *hours_ago,
                g.label,
                has_model.then_some(g.label),
                has_model.then_some("anthropic"),
                None,
                *outcome,
                matches!(*outcome, "upstream_error" | "gate_blocked").then_some("rate-limited"),
            )
        })
        .collect();
    served_answer(
        crate::handlers::status::panel_fixtures::fixture_config(),
        &seeds,
        &json!({"window": "all", "group_by": "model"}),
    )
}

/// The error rate is failures over successes plus failures: cancellations,
/// disconnects and requests never sent added to a group leave its rate where it
/// was, and a group of nothing else has no rate (a faint `-`), while Requests
/// counts every arrival. The opened row lists each non-zero count on its own
/// line under "Not in error rate", a request that left before a model was picked
/// counted once, and has no such block when all are zero. "Not sent" says what
/// it means on hover and to a screen reader. The column's hint says what the
/// rate leaves out. Read through the route from a ledger long enough to be
/// read in slices.
///
/// Mutation checks: errorRate dividing by `m.requests` -> red (`busy` reads
/// 2.3%); endedEarlyBlock left out of trafficRow -> red; its disconnect line
/// adding `client_disconnect_pre_dispatch` -> red (4 for 2); the column's
/// title dropped -> red; `hint` left out of the Not sent entry -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_traffic_error_rate_leaves_out_requests_that_ended_early() {
    use crate::handlers::status::panel_fixtures::FIXTURE_NOW_MS;
    let answer = outcomes_answer();
    let earliest = answer["data"]["earliest_ms"].as_i64().expect("an instant");
    assert!(
        FIXTURE_NOW_MS - earliest > SLICED_SPAN_MS,
        "positive control: the read is sliced"
    );
    let early = &group(&answer, "abandoned")["metrics"];
    assert_eq!(
        early["client_disconnect_pre_dispatch"], early["client_disconnect_total"],
        "positive control: every disconnect here came before a model: {early:#}"
    );
    let mixed = &group(&answer, "busy")["metrics"];
    assert_eq!(
        (
            &mixed["client_disconnect_pre_dispatch"],
            &mixed["client_disconnect_total"]
        ),
        (&json!(4), &json!(11)),
        "positive control: disconnects before and after a model: {mixed:#}"
    );
    let labels: Vec<&str> = OUTCOME_GROUPS.iter().map(|g| g.label).collect();

    let out = observe("traffic?range=all", answer, &labels);

    for g in &OUTCOME_GROUPS {
        let label = g.label;
        let r = row(&out, label);
        assert_eq!(r["rate"], g.rate, "`{label}`: {r:#}");
        assert_eq!(
            r["rate_faint"],
            matches!(g.rate, "-" | "0%"),
            "`{label}`: {r:#}"
        );
        assert_eq!(r["requests"], g.requests().to_string(), "`{label}`: {r:#}");
        let want = g.ended_rows();
        let ended = &out["details"][id_key(label)]["ended"];
        if want.is_empty() {
            assert_eq!(*ended, Value::Null, "`{label}`: {ended:#}");
        } else {
            assert_eq!(ended["head"], "Not in error rate", "`{label}`: {ended:#}");
            assert_eq!(tally_rows(ended), want, "`{label}`: {ended:#}");
            for r in ended["rows"].as_array().expect("rows") {
                let (title, read) = if r["name"] == "Not sent" {
                    let read = format!("Not sent - {NOT_SENT_MEANING}");
                    (json!(NOT_SENT_MEANING), json!(read))
                } else {
                    (Value::Null, r["name"].clone())
                };
                assert_eq!(r["name_title"], title, "`{label}`: {r:#}");
                assert_eq!(r["name_read"], read, "`{label}`: {r:#}");
            }
        }
    }
    let hint = out["titles"]
        .as_array()
        .expect("titles")
        .iter()
        .find(|t| t[0] == "Error rate")
        .unwrap_or_else(|| panic!("an `Error rate` column in {out:#}"))[1]
        .as_str()
        .unwrap_or_else(|| panic!("the `Error rate` column has a hint: {out:#}"));
    assert!(
        hint.contains("disconnected, cancelled and not sent requests are left out"),
        "{hint}"
    );
}

/// A closed row counts the requests its error rate leaves out under its Requests
/// figure: one line per kind with any, in the opened row's order, each
/// disconnect once whether or not a model had been picked, in the faint color
/// of a note (requests not sent in the failure color) and right-aligned under the figure and the column's head. A row
/// with none draws its figure alone. At every supported size the page
/// never scrolls sideways, the lines add no scroll inside the card where the
/// table fits, and the row opens from its focused toggle to the
/// same counts under their full names, its lines staying.
///
/// Mutation checks: requestsFigure returning the figure alone -> red; its
/// lines drawn for a zero count -> red (`steady`); earlyEndings reading
/// `client_disconnect_pre_dispatch` -> red (`busy`); `.ended-line` losing
/// `display: block` -> red (two kinds on one line); its negative margin
/// dropped -> red at 1024 px (the table scrolls in its card); the
/// `.ended-line.neg` rule dropped -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_traffic_a_closed_row_counts_the_requests_that_ended_early() {
    let answer = outcomes_answer();
    for setup in &WIDTH_SETUPS {
        let preferences =
            json!({ "webkit": { "webprefs": { "default_font_size": setup.font_px } } });
        let out = browser::run_scenario_in_profile(
            &traffic_scenario(
                "traffic-ended-lines",
                "traffic?range=all&sort=traffic-groups.requests.desc",
                &[
                    ("routectlTrafficAnswers", json!({ "model": answer })),
                    ("routectlTrafficOpen", json!([id_key("busy")])),
                ],
            ),
            &[setup.window],
            &preferences,
        )
        .result;
        let at = setup.name;
        assert_eq!(
            out["root_font_px"].as_f64(),
            Some(f64::from(setup.font_px)),
            "{at}: {out:#}"
        );
        assert_eq!(out["page_scrolls_sideways"], false, "{at}: {out:#}");
        assert_eq!(out["overflows"], !setup.must_fit, "{at}: {out:#}");
        let drawn = out["rows"].as_array().expect("rows");
        let requests: Vec<usize> = drawn
            .iter()
            .map(|r| {
                let g = OUTCOME_GROUPS.iter().find(|g| r["label"] == g.label);
                g.expect("a known group").requests()
            })
            .collect();
        assert_eq!(requests.len(), OUTCOME_GROUPS.len(), "{at}: {out:#}");
        assert!(
            requests.is_sorted_by(|a, b| a >= b),
            "{at}: sorted by requests: {requests:?}"
        );
        for g in &OUTCOME_GROUPS {
            assert_ended_lines(row(&out, g.label), g, &out, at);
        }
        let opened = &out["opened"];
        assert_eq!(opened["focused"], true, "{at}: {opened:#}");
        assert_eq!(opened["expanded"], "true", "{at}: {opened:#}");
        assert_eq!(
            tally_rows(&opened["ended"]),
            rows_of(&[
                ("Not sent", "13"),
                ("Client disconnected", "11"),
                ("Cancelled", "10")
            ]),
            "{at}: {opened:#}"
        );
        assert_eq!(
            opened["lines"],
            json!(["13 not sent", "11 disconnected", "10 cancelled"]),
            "{at}: {opened:#}"
        );
    }
}

/// A closed row's lines and an opened row's list name the requests not sent
/// first, then the disconnected, then the cancelled, with any one kind missing
/// and with the errors missing.
///
/// Mutation check: move the Not sent entry of earlyEndings last -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_traffic_not_sent_leads_the_left_out_requests_with_any_kind_missing() {
    let group = |label, [errors, not_sent, disconnected, cancelled]: [usize; 4]| OutcomeGroup {
        label,
        ok: 1,
        errors,
        disconnected,
        undispatched: 0,
        cancelled,
        not_sent,
        rate: "",
    };
    let groups = [
        group("all-kinds", [1, 2, 3, 4]),
        group("no-errors", [0, 2, 3, 4]),
        group("no-not-sent", [1, 0, 3, 4]),
        group("no-disconnected", [1, 2, 0, 4]),
        group("no-cancelled", [1, 2, 3, 0]),
    ];
    let answer = outcomes_answer_of(&groups);
    for g in &groups {
        let out = browser::run_scenario(&traffic_scenario(
            "traffic-ended-lines",
            "traffic?range=all",
            &[
                ("routectlTrafficAnswers", json!({ "model": answer })),
                ("routectlTrafficOpen", json!([id_key(g.label)])),
            ],
        ))
        .result;

        let at = g.label;
        let closed: Vec<&str> = row(&out, at)["lines"]
            .as_array()
            .expect("lines")
            .iter()
            .map(|l| l["text"].as_str().expect("a line's text"))
            .collect();
        assert_eq!(closed, g.ended_lines(), "{at}: {out:#}");
        let opened = &out["opened"];
        assert_eq!(tally_rows(&opened["ended"]), g.ended_rows(), "{at}");
        assert_eq!(opened["lines"], json!(g.ended_lines()), "{at}");
    }
}

/// "Not sent" in an opened row is a keyboard stop that explains itself on
/// focus as on hover, at every supported size and with nothing placed
/// differently than by a plain name; two opened rows share no id. A closed
/// row's one stop is its toggle, with requests not sent or without. Focus and
/// the open hint stay through a refresh that changes the count.
///
/// Mutation checks: requestsFigure passing an id prefix to earlyEndingLines ->
/// red (a stop per closed row); endedEarlyBlock given one prefix for every row
/// -> red (repeated ids); its hint left out -> red (no stop).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_traffic_not_sent_explains_itself_in_opened_rows_only() {
    let first = outcomes_answer();
    let mut second = first.clone();
    let busy = second["data"]["groups"]
        .as_array_mut()
        .expect("groups")
        .iter_mut()
        .find(|g| g["label"] == "busy")
        .expect("the busy group");
    busy["metrics"]["not_sent_total"] = json!(14);
    let opened = ["busy", "held"];
    for setup in &WIDTH_SETUPS {
        let preferences =
            json!({ "webkit": { "webprefs": { "default_font_size": setup.font_px } } });
        let out = browser::run_scenario_in_profile(
            &traffic_scenario(
                "traffic-not-sent-hint",
                "traffic?range=all",
                &[
                    (
                        "routectlTrafficAnswers",
                        json!({ "model": [&first, &second] }),
                    ),
                    ("routectlTrafficOpen", json!(opened.map(id_key))),
                ],
            ),
            &[setup.window],
            &preferences,
        )
        .result;
        let at = setup.name;
        assert_eq!(
            out["root_font_px"].as_f64(),
            Some(f64::from(setup.font_px)),
            "{at}: {out:#}"
        );
        let closed: Vec<&str> = out["stops_closed"]
            .as_array()
            .expect("stops")
            .iter()
            .map(|s| s.as_str().expect("an id"))
            .collect();
        assert_eq!(closed.len(), OUTCOME_GROUPS.len(), "{at}: {closed:?}");
        assert!(
            closed.iter().all(|s| s.ends_with("-toggle")),
            "{at}: {closed:?}"
        );
        let want: Vec<String> = closed
            .iter()
            .flat_map(|toggle| {
                let row = toggle.trim_end_matches("-toggle");
                let is_open = opened
                    .iter()
                    .any(|label| row == format!("traffic-groups-{}", id_key(label)));
                let hint = is_open.then(|| format!("{row}-{}", id_key("Not sent")));
                std::iter::once((*toggle).to_owned()).chain(hint)
            })
            .collect();
        assert_eq!(out["stops_open"], json!(want), "{at}");
        assert_eq!(out["repeated_ids"], json!([]), "{at}");
        for (label, seen) in opened.iter().zip(out["labels"].as_array().expect("labels")) {
            assert_not_sent_label(seen, "Not sent", &format!("`{label}` at {at}"));
        }
        for (state, count) in [("before", "13"), ("after", "14")] {
            let hint = &out[state]["hint"];
            assert_eq!(out[state]["count"], count, "{at}: {out:#}");
            assert_eq!(hint["focused"], true, "{state} at {at}: {out:#}");
            assert_eq!(hint["shown"], true, "{state} at {at}: {out:#}");
            assert_eq!(hint["text"], NOT_SENT_MEANING, "{state} at {at}: {out:#}");
            assert_hint_beside(hint, &format!("{state} at {at}"));
        }
        assert_boxes_unmoved(&out["boxes"], at);
    }
}

/// One closed row of `traffic-ended-lines` against its group.
fn assert_ended_lines(r: &Value, g: &OutcomeGroup, out: &Value, at: &str) {
    let at = format!("`{}` at {at}", g.label);
    assert_eq!(r["closed"], true, "{at}: {r:#}");
    assert_eq!(
        r["toggle_name"],
        format!("Details for {}", g.label),
        "{at}: {r:#}"
    );
    let lines = r["lines"].as_array().expect("lines");
    let texts: Vec<&str> = lines
        .iter()
        .map(|l| l["text"].as_str().expect("a line's text"))
        .collect();
    assert_eq!(texts, g.ended_lines(), "{at}: {r:#}");
    let spoken: Vec<String> = std::iter::once(g.requests().to_string())
        .chain(g.ended_lines())
        .collect();
    assert_eq!(r["spoken"], spoken.join(" "), "{at}: {r:#}");
    let edge = box_edge_of(&r["cell_right"]);
    assert!(
        (edge - box_edge_of(&out["head_right"])).abs() <= 1.0,
        "{at}: {r:#}"
    );
    assert!(
        (box_edge(&r["figure_box"], "right") - edge).abs() <= 1.0,
        "{at}: the figure is right-aligned: {r:#}"
    );
    let mut above = box_edge(&r["figure_box"], "bottom");
    for line in lines {
        assert!(
            (box_edge(&line["box"], "right") - edge).abs() <= 1.0,
            "{at}: the line is right-aligned: {r:#}"
        );
        assert!(
            box_edge(&line["box"], "top") >= above - 1.0,
            "{at}: one kind per line: {r:#}"
        );
        assert!(
            box_edge(&line["box"], "top") >= box_edge(&r["name_box"], "bottom") - 1.0,
            "{at}: the line is clear of the row's name: {r:#}"
        );
        above = box_edge(&line["box"], "bottom");
        let is_unsent = line["text"]
            .as_str()
            .is_some_and(|t| t.ends_with("not sent"));
        let color = if is_unsent { "neg" } else { "faint" };
        assert_eq!(line["color"], out[color], "{at}: {r:#}");
    }
}

fn box_edge_of(edge: &Value) -> f64 {
    edge.as_f64().expect("an edge")
}

/// Sorted by error rate, a group with no rate comes last ascending and
/// descending alike, never among the zero rates.
///
/// Mutation check: errorRate returning 0 with no success and no failure ->
/// red (the three groups sort first ascending).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_traffic_a_group_with_no_error_rate_sorts_last_both_ways() {
    let answer = outcomes_answer();
    let unrated = ["abandoned", "held", "withdrawn"];

    for (dir, rated) in [
        ("asc", ["clean", "busy", "steady", "failing", "lone"]),
        ("desc", ["lone", "failing", "busy", "steady", "clean"]),
    ] {
        let hash: &'static str = Box::leak(
            format!("traffic?range=all&sort=traffic-groups.errors.{dir}").into_boxed_str(),
        );
        let out = observe(hash, answer.clone(), &[]);
        assert_eq!(
            out["sorted_headers"],
            json!(["Error rate"]),
            "{dir}: {out:#}"
        );
        let drawn: Vec<&str> = out["rows"]
            .as_array()
            .expect("rows")
            .iter()
            .map(|r| r["label"].as_str().expect("a label"))
            .collect();
        assert_eq!(drawn, [&rated[..], &unrated[..]].concat(), "{dir}");
    }
}

/// One ledger row of the sourced fixture: the credential that served it, its
/// provider, its model, its input tokens in millions and its age in days.
type Sourced = (
    crate::handlers::status::query::fixture::RowCredential<'static>,
    &'static str,
    &'static str,
    i64,
    i64,
);

mod sourced {
    use crate::handlers::status::query::fixture::RowCredential;

    /// The provider name every source is served under, and its model, priced
    /// at a dollar per million input tokens.
    pub(super) const PROVIDER: &str = "shared";
    pub(super) const MODEL: &str = "sourced-model";
    /// A second provider whose one model has no price.
    pub(super) const UNPRICED_PROVIDER: &str = "unlisted";
    pub(super) const UNPRICED_MODEL: &str = "unlisted-model";

    pub(super) const LOGIN: RowCredential<'static> = RowCredential::Login("anthropic#work");
    pub(super) const KEY: RowCredential<'static> = RowCredential::Key;
    pub(super) const CLIENT: RowCredential<'static> = RowCredential::Client;
    pub(super) const UNRECORDED: RowCredential<'static> = RowCredential::Unrecorded;
}

/// All four sources under one provider name, $31 in all, over a span the
/// query reads in slices.
pub(super) const FOUR_SOURCES: &[Sourced] = &[
    (sourced::LOGIN, sourced::PROVIDER, sourced::MODEL, 1, 1),
    (sourced::KEY, sourced::PROVIDER, sourced::MODEL, 2, 2),
    (sourced::KEY, sourced::PROVIDER, sourced::MODEL, 16, 19),
    (sourced::CLIENT, sourced::PROVIDER, sourced::MODEL, 4, 12),
    (sourced::UNRECORDED, sourced::PROVIDER, sourced::MODEL, 8, 6),
];

/// The names the page gives the four sources, in its order, with their dollars
/// in `FOUR_SOURCES`.
const FOUR_SOURCE_LINES: [(&str, &str); 4] = [
    ("Managed login", "$1.00"),
    ("Configured credential", "$18.00"),
    ("Client-provided", "$4.00"),
    ("Unknown", "$8.00"),
];

/// The route's all-time answer by `group_by` over a ledger holding `rows`, in
/// day-wide buckets when `is_bucketed`. Positive control: the read is sliced.
pub(super) fn sourced_answer(rows: &[Sourced], group_by: &str, is_bucketed: bool) -> Value {
    use crate::handlers::status::panel_fixtures::{FIXTURE_NOW_MS, fixture_config};
    use crate::handlers::status::query::fixture::{LedgerRow, query_answer, seed_rows};
    let mut config = fixture_config();
    for (provider, model, usd) in [
        (sourced::PROVIDER, sourced::MODEL, Some(1.0)),
        (sourced::UNPRICED_PROVIDER, sourced::UNPRICED_MODEL, None),
    ] {
        config.providers.insert(
            provider.to_owned(),
            routectl_router::ProviderEntry::anthropic_api("env://ROUTECTL_PAGE_KEY_TEST"),
        );
        let mut entry = routectl_router::ModelEntry::new(provider, "up-sourced");
        entry.pricing = usd.map(|usd| routectl_router::PricingConfig {
            input_per_mtok: Some(usd),
            ..Default::default()
        });
        config.models.insert(model.to_owned(), entry);
    }
    let ledger: Vec<LedgerRow<'_>> = rows
        .iter()
        .enumerate()
        .map(
            |(i, &(credential, provider, model, mtok, days))| LedgerRow {
                id: format!("sourced-{i}"),
                ts_ms: FIXTURE_NOW_MS - days * 86_400_000,
                model,
                upstream: "up-sourced",
                provider,
                kind: "anthropic-api",
                credential,
                outcome: "ok",
                class: None,
                tokens: (mtok * 1_000_000, 0, 0, 0),
                latency_ms: 900,
                ttfb_ms: 200,
            },
        )
        .collect();
    let dir = tempfile::tempdir().expect("a temp dir");
    let db_path = dir.path().join("usage.db");
    seed_rows(&db_path, &ledger);
    let mut body = json!({"window": "all", "group_by": group_by});
    if is_bucketed {
        body["bucket"] = json!("day");
    }
    let panel = query_answer(
        &db_path,
        config,
        body.to_string().as_bytes(),
        FIXTURE_NOW_MS,
    )
    .expect("the route takes the body");
    assert!(panel.unavailable.is_none(), "the fixture read succeeds");
    let answer = serde_json::to_value(panel).expect("the query panel serializes");
    let earliest = answer["data"]["earliest_ms"].as_i64().expect("an instant");
    assert!(
        FIXTURE_NOW_MS - earliest > SLICED_SPAN_MS,
        "the read is sliced"
    );
    answer
}

/// `observe` for any grouping, every group of `answer` opened.
fn observe_sources(group_by: &str, answer: &Value) -> Value {
    let keys: Vec<String> = answer["data"]["groups"]
        .as_array()
        .expect("groups")
        .iter()
        .map(|g| id_key(g["label"].as_str().expect("a label")))
        .collect();
    let hash: &'static str =
        Box::leak(format!("traffic?range=all&group={group_by}").into_boxed_str());
    browser::run_scenario(&traffic_scenario(
        "traffic-observe",
        hash,
        &[
            ("routectlTrafficAnswers", json!({ group_by: answer })),
            ("routectlTrafficOpen", json!(keys)),
        ],
    ))
    .result
}

/// A dollar text as drawn (`$4.00`), in cents.
fn cents(text: &str) -> i64 {
    let digits: String = text.chars().filter(char::is_ascii_digit).collect();
    assert!(text.starts_with('$') && text.contains('.'), "`{text}`");
    digits.parse().expect("cents")
}

/// All four credential sources under one provider name are one $31
/// figure under every grouping, each priced dollar in it once, and the opened
/// rows list each source's part. By model, alias, provider and client the sources are
/// one group, which lists all four in one fixed order; by seat each is a group
/// of its own, and their figures and lines add up to the same.
///
/// Mutation checks: `unknown` left out of the sum -> red; costSourcesBlock left out of
/// trafficRow -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_traffic_cost_holds_every_credential_source_under_every_grouping() {
    for dim in routectl_usage::GroupDim::ALL {
        let by = dim.as_str();
        let answer = sourced_answer(FOUR_SOURCES, by, false);

        let out = observe_sources(by, &answer);
        let details_of = |row: &Value| {
            let key = row["key"].as_str().expect("a row key");
            &out["details"][key]["sources"]
        };

        let rows = out["rows"].as_array().expect("rows");
        let total: i64 = rows
            .iter()
            .map(|r| cents(r["cost"]["shown"].as_str().expect("a figure")))
            .sum();
        assert_eq!(total, 3_100, "by {by}: {out:#}");
        assert_no_old_cost_mark(&out["old_marks"], by);
        let mut lines: std::collections::BTreeMap<String, i64> = Default::default();
        for r in rows {
            let block = details_of(r);
            let listed = if block.is_null() {
                let shown = r["cost"]["shown"].as_str().expect("a figure");
                rows_of(&[("Configured credential", shown)])
            } else {
                tally_rows(block)
            };
            for (name, usd) in listed {
                *lines.entry(name).or_default() += cents(&usd);
            }
        }
        let want: std::collections::BTreeMap<String, i64> = FOUR_SOURCE_LINES
            .iter()
            .map(|(name, usd)| ((*name).to_owned(), cents(usd)))
            .collect();
        assert_eq!(lines, want, "by {by}: {out:#}");
        if dim == routectl_usage::GroupDim::Seat {
            let mut seats: Vec<(&str, &str)> = rows
                .iter()
                .map(|r| {
                    let shown = r["cost"]["shown"].as_str().expect("a figure");
                    (r["key"].as_str().expect("a row key"), shown)
                })
                .collect();
            seats.sort_unstable();
            assert_eq!(
                seats,
                [
                    (id_key("#shared").as_str(), "$18.00"),
                    (id_key("(client-provided)").as_str(), "$4.00"),
                    (id_key("(unattributed)").as_str(), "$8.00"),
                    (id_key("anthropic#work").as_str(), "$1.00"),
                ],
                "{out:#}"
            );
        } else {
            assert_eq!(rows.len(), 1, "by {by}: {out:#}");
            let block = details_of(&rows[0]);
            assert_eq!(rows[0]["cost"]["shown"], "$31.00", "by {by}: {out:#}");
            assert_eq!(block["head"], "Cost by credential", "by {by}: {block:#}");
            assert_eq!(tally_rows(block), rows_of(&FOUR_SOURCE_LINES), "by {by}");
        }
    }
}

/// Traffic by seat draws a configured account by its name, with its key in
/// the title, and a group with no name (an account the config no longer
/// names, a request with no credential recorded) as its key, with no title.
/// The key still identifies the row: its id and the row the page opens. A
/// sort by Group follows the drawn text both ways, which by key would be
/// another order.
///
/// Mutation checks: draw `g.label` in groupName -> red; leave the title out
/// of groupCell -> red; sort the Group column by `g.label` -> red; key the
/// rows by groupName -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_traffic_by_seat_draws_names_and_keeps_keys() {
    let want = |key: &str, name: &str, title: Option<&str>| {
        json!([id_key(key), name, title, format!("Details for {name}")])
    };
    let ascending = [
        want("(unattributed)", "(unattributed)", None),
        want("#anthropic", "anthropic", Some("#anthropic")),
        want("anthropic#retired", "anthropic#retired", None),
        want("anthropic#a", "claude-seat (a)", Some("anthropic#a")),
        want("#compat", "compat", Some("#compat")),
    ];
    let descending: Vec<Value> = ascending.iter().rev().cloned().collect();
    for (hash, expected) in [
        (
            "traffic?group=seat&sort=traffic-groups.group.asc",
            ascending.to_vec(),
        ),
        (
            "traffic?group=seat&sort=traffic-groups.group.desc",
            descending,
        ),
    ] {
        let out = browser::run_scenario(&traffic_scenario(
            "traffic-observe",
            hash,
            &[("routectlTrafficOpen", json!([id_key("anthropic#a")]))],
        ))
        .result;

        let drawn: Vec<Value> = out["rows"]
            .as_array()
            .expect("rows")
            .iter()
            .map(|r| json!([r["key"], r["label"], r["label_title"], r["toggle_name"]]))
            .collect();
        assert_eq!(drawn, expected, "{hash}");
        assert_eq!(out["hash"], format!("#{hash}"));
    }
}

/// Client-provided traffic is named in the opened row of the provider that
/// served it when it has no price, with a dash for its dollars, and a provider
/// that served nothing but its configured credential has no such block.
///
/// Mutation checks: costSourcesBlock listing priced sources alone -> red;
/// drawing the block for a configured credential alone -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_traffic_an_unpriced_client_request_is_named_under_its_provider() {
    use sourced::{CLIENT, KEY, MODEL, PROVIDER, UNPRICED_MODEL, UNPRICED_PROVIDER};
    let answer = sourced_answer(
        &[
            (CLIENT, UNPRICED_PROVIDER, UNPRICED_MODEL, 4, 12),
            (KEY, PROVIDER, MODEL, 2, 1),
        ],
        "provider",
        false,
    );

    let out = observe_sources("provider", &answer);

    let unpriced = row(&out, UNPRICED_PROVIDER);
    assert_eq!(unpriced["cost"]["shown"], "-", "{unpriced:#}");
    assert_eq!(unpriced["cost"]["faint"], true, "{unpriced:#}");
    assert_eq!(
        unpriced["cost"]["title"], "leaves out unlisted-model requests (no price)",
        "{unpriced:#}"
    );
    assert_eq!(
        tally_rows(&out["details"][id_key(UNPRICED_PROVIDER)]["sources"]),
        rows_of(&[("Client-provided", "-")]),
        "{out:#}"
    );
    assert_eq!(row(&out, PROVIDER)["cost"]["shown"], "$2.00", "{out:#}");
    assert_eq!(
        out["details"][id_key(PROVIDER)]["sources"],
        Value::Null,
        "{out:#}"
    );
}

/// An opened row follows its sources from one poll to the next: a source the
/// page has no name for is listed last under its own token, and once only the
/// configured credential is left, the list is gone while the row stays open.
///
/// Mutation check: credentialSourceTokens dropping a token it has no name for
/// -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_traffic_the_source_list_follows_the_next_answer() {
    let configured = ("configured_credential", Some(2.0));
    let with = |sources: &[(&str, Option<f64>)]| {
        let mut answer = dense_with(&[("model-01", cost_fields(sources, &[], 0))]);
        let groups = answer["data"]["groups"].as_array_mut().expect("groups");
        groups.retain(|g| g["label"] == "model-01");
        answer
    };
    let answers = [
        with(&[("later_source", Some(16.0)), configured, ("unknown", None)]),
        with(&[configured]),
        with(&[configured, ("client_provided", Some(4.0))]),
    ];

    let out = browser::run_scenario(&traffic_scenario(
        "traffic-sources-across-answers",
        "traffic",
        &[
            ("routectlTrafficAnswers", json!({ "model": answers })),
            ("routectlTrafficOpen", json!([id_key("model-01")])),
        ],
    ))
    .result;

    let seen = out.as_array().expect("one observation per answer");
    assert_eq!(seen.len(), answers.len(), "{out:#}");
    for obs in seen {
        assert_eq!(obs["detail_shown"], true, "{out:#}");
    }
    assert_eq!(seen[0]["cost"]["shown"], "$18.00", "{out:#}");
    assert_eq!(
        tally_rows(&seen[0]["sources"]),
        rows_of(&[
            ("Configured credential", "$2.00"),
            ("Unknown", "-"),
            ("later_source", "$16.00"),
        ]),
        "{out:#}"
    );
    assert_eq!(seen[1]["cost"]["name"], "$2.00", "{out:#}");
    assert_eq!(seen[1]["sources"], Value::Null, "{out:#}");
    assert_eq!(seen[2]["cost"]["shown"], "$6.00", "{out:#}");
    assert_eq!(
        tally_rows(&seen[2]["sources"]),
        rows_of(&[
            ("Configured credential", "$2.00"),
            ("Client-provided", "$4.00"),
        ]),
        "{out:#}"
    );
}

/// The population each timing is read over is said once, on its own
/// keys: no line under the table repeats it, and every latency and time to
/// first token key of an opened row carries it as its hover and in its
/// spoken name, the shown key staying short. The cache hit column says how
/// it is weighted.
///
/// Mutation checks: timingPairs dropping the population from its pairs ->
/// red (no hover, spoken name is the bare key); a note line with
/// LATENCY_POPULATION drawn under the table -> red; the cache hit column
/// title dropped -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_traffic_timing_population_is_said_once_on_its_labels() {
    let out = observe("traffic", dense_answer(), &["model-01"]);

    let latency = "over every request sent to a provider, failures included";
    let ttft = "over streamed successes";
    let visible = out["visible_text"].as_str().expect("the view's text");
    for population in [latency, ttft] {
        assert!(
            !visible.contains(population),
            "`{population}` is written on the view: {out:#}"
        );
    }
    let pairs = out["details"][id_key("model-01")]["pairs"]
        .as_array()
        .expect("pairs");
    let terms: Vec<&str> = pairs
        .iter()
        .map(|p| p["term"].as_str().expect("a term"))
        .collect();
    assert_eq!(
        terms,
        [
            "TTFT p50",
            "TTFT p90",
            "TTFT p99",
            "Latency p50",
            "Latency p90",
            "Latency p99"
        ],
        "{out:#}"
    );
    for pair in pairs {
        let term = pair["term"].as_str().expect("a term");
        let population = if term.starts_with("TTFT") {
            ttft
        } else {
            latency
        };
        assert_eq!(pair["term_title"], population, "{pair:#}");
        assert_eq!(
            pair["term_spoken"],
            format!("{term} ({population})"),
            "{pair:#}"
        );
    }
    let cache_hit = out["titles"]
        .as_array()
        .expect("titles")
        .iter()
        .find(|t| t[0] == "Cache hit")
        .unwrap_or_else(|| panic!("a `Cache hit` column in {out:#}"))[1]
        .clone();
    assert_eq!(
        cache_hit,
        "Reported hits and misses, weighted by prompt tokens."
    );
}

/// An opened row's errors are one class per row, most frequent first, each
/// count in one right-aligned column: N classes are N rows, no row holds a
/// list, and every count ends at one x.
///
/// Mutation checks: errorClassBlock joining the classes into one row with
/// `, ` -> red; drop `justify-self: end` from `.traffic-tally-count` -> red
/// (the counts end at different x).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_traffic_detail_lists_one_error_class_per_row() {
    let classes = every_error_class();
    let answer = dense_with(&[(
        "model-01",
        json!({"errors": 67, "errors_by_class": classes.clone()}),
    )]);

    let out = observe("traffic", answer, &["model-01"]);

    let errors = &out["details"][id_key("model-01")]["errors"];
    assert_eq!(errors["head"], "Errors", "{out:#}");
    let rows = tally_rows(errors);
    assert_eq!(
        rows.len(),
        classes.as_object().expect("classes").len(),
        "{out:#}"
    );
    assert_eq!(
        rows[..3],
        rows_of(&[("Rate limited", "11"), ("Auth", "10"), ("Bad request", "9")])[..],
        "most frequent first: {out:#}"
    );
    for (name, count) in &rows {
        assert!(
            !name.contains(", ") && !count.contains(", "),
            "a row holds a list: {name} {count}"
        );
    }
    let rights: Vec<f64> = errors["rows"]
        .as_array()
        .expect("rows")
        .iter()
        .map(|r| r["value_box"]["right"].as_f64().expect("a right edge"))
        .collect();
    let spread = rights.iter().copied().fold(f64::MIN, f64::max)
        - rights.iter().copied().fold(f64::MAX, f64::min);
    assert!(spread < 1.0, "counts end at different x: {rights:?}");
    let widths: Vec<f64> = errors["rows"]
        .as_array()
        .expect("rows")
        .iter()
        .map(|r| {
            r["value_box"]["right"].as_f64().unwrap() - r["value_box"]["left"].as_f64().unwrap()
        })
        .collect();
    assert!(
        widths.iter().copied().fold(f64::MIN, f64::max)
            > widths.iter().copied().fold(f64::MAX, f64::min) + 1.0,
        "positive control: the counts differ in width: {widths:?}"
    );
}

/// The card's hint is there only when groups with no requests are left
/// out, and then says how many; the row count and the range are already on
/// screen, so a table with every group listed carries no hint.
///
/// Mutation check: return a hint for `omitted === 0` in trafficHint -> red
/// (the dense table carries one).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_traffic_hint_names_only_the_hidden_groups() {
    let listed = observe("traffic", dense_answer(), &[]);
    let mut answer = dense_answer();
    let groups = answer["data"]["groups"].as_array_mut().expect("groups");
    for g in groups.iter_mut().take(2) {
        g["metrics"]["requests"] = json!(0);
    }

    let hidden = observe("traffic", answer, &[]);

    assert_eq!(listed["card_hint"], Value::Null, "{listed:#}");
    assert_eq!(
        hidden["card_hint"], "2 groups with no requests hidden",
        "{hidden:#}"
    );
}

/// The scope strip's heading names what the scope holds (a model on a
/// provider, a provider alone, a model alone), and no subline repeats it.
///
/// Mutation check: pass a hint to scopeStrip in trafficControls -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_traffic_scope_strip_says_its_scope_once() {
    let rows = [
        (
            "traffic?scope=anthropic&model=sonnet",
            "Scoped to model sonnet on provider anthropic",
        ),
        ("traffic?scope=anthropic", "Scoped to anthropic"),
        ("traffic?model=sonnet", "Scoped to model sonnet"),
    ];
    for (hash, want) in rows {
        let out = observe(hash, dense_answer(), &[]);
        assert_eq!(out["scope_title"], want, "`{hash}`: {out:#}");
        assert_eq!(out["scope_hint"], Value::Null, "`{hash}`: {out:#}");
    }
}

/// A Traffic read that fails says so in plain words, that it retries, and
/// the last good read when there was one, with the technical code kept as a
/// line of its own: on a cold load (nothing read yet, the daemon
/// unreachable) and after a good read (the ledger then unavailable).
///
/// Mutation check: viewSection called without the failed-read sentence ->
/// red (the card reads only its code).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_traffic_a_failed_read_says_what_failed_in_plain_words() {
    let run = |mode: &str| {
        browser::run_scenario(&traffic_scenario(
            "traffic-read-failed",
            "traffic",
            &[("routectlTrafficFail", json!(mode))],
        ))
        .result
    };

    let cold = run("network");
    assert_eq!(
        cold["card"]["lead"], "Couldn't read traffic from routectl; retrying",
        "{cold:#}"
    );
    assert_eq!(cold["card"]["code"], "transport failure", "{cold:#}");

    let warm = run("unavailable-after-first");
    let lead = warm["card"]["lead"].as_str().expect("a lead sentence");
    assert!(
        lead.starts_with("Couldn't read traffic from routectl; retrying - last good read "),
        "{warm:#}"
    );
    assert!(
        warm["card"]["code"]
            .as_str()
            .is_some_and(|c| c == "db_unavailable"),
        "{warm:#}"
    );
}

/// The served answer of the client grouping over a ledger with rows of every
/// stored client token, a token this page has no name for, and none.
fn clients_answer() -> Value {
    use crate::handlers::status::panel_fixtures::FIXTURE_NOW_MS;
    use crate::handlers::status::query::fixture::{Seed, query_answer, seed_ledger};
    let clients: [(Option<&str>, usize); 5] = [
        (Some("claude_code"), 5),
        (Some("new_client"), 4),
        (Some("other"), 1),
        (None, 2),
        (Some("codex_cli"), 1),
    ];
    let ids: Vec<(String, Option<&str>)> = clients
        .iter()
        .flat_map(|&(token, n)| (0..n).map(move |i| (format!("{token:?}-{i}"), token)))
        .collect();
    let seeds: Vec<Seed<'_>> = ids
        .iter()
        .map(|(id, _)| (id.as_str(), 1, "a", Some("m"), Some("p"), None, "ok", None))
        .collect();
    let dir = tempfile::tempdir().expect("a temp dir");
    let db_path = dir.path().join("usage.db");
    seed_ledger(&db_path, &seeds, FIXTURE_NOW_MS);
    let db = routectl_usage::open(&db_path).expect("open the ledger");
    for (id, token) in &ids {
        db.conn()
            .execute(
                "UPDATE requests SET harness = ?2 WHERE request_id = ?1",
                rusqlite::params![id, token],
            )
            .expect("set the client");
    }
    let panel = query_answer(
        &db_path,
        routectl_router::Config::default(),
        br#"{"window":"all","group_by":"client"}"#,
        FIXTURE_NOW_MS,
    )
    .expect("the route takes the body");
    serde_json::to_value(panel).expect("the query panel serializes")
}

/// The client grouping names the clients it knows, shows a token it does not
/// know as sent, and sorts by the names it shows; the picker stays one line
/// inside the window at every supported size. A client's name is a word, not
/// an identifier to copy, so it is in the sans.
///
/// Mutation checks: return g.label from groupName -> red; leave the row name
/// out of trafficRow -> red (the toggles); build the Group column with K for
/// every grouping -> red (monospace).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_traffic_names_each_client_and_shows_an_unknown_one_as_sent() {
    let answer = clients_answer();
    for setup in &PANEL_SETUPS {
        let preferences =
            json!({ "webkit": { "webprefs": { "default_font_size": setup.font_px } } });

        let out = browser::run_scenario_in_profile(
            &traffic_scenario(
                "traffic-names",
                "traffic?range=all&group=client",
                &[("routectlTrafficAnswers", json!({ "client": answer }))],
            ),
            &[setup.window],
            &preferences,
        )
        .result;

        let at = setup.name;
        let names = ["Claude Code", "new_client", "Other", "Codex"];
        assert_eq!(out["view"]["title"], "By client", "{at}: {out:#}");
        assert_eq!(out["view"]["pressed"], "Client", "{at}: {out:#}");
        assert_eq!(out["view"]["rows"], json!(names), "{at}: {out:#}");
        assert_eq!(out["view"]["monospace"], json!([]), "{at}: {out:#}");
        assert_eq!(
            out["toggles"],
            json!(names.map(|name| format!("Details for {name}"))),
            "{at}"
        );
        assert_eq!(out["sort"], "ascending", "{at}: {out:#}");
        assert_eq!(
            out["sorted"],
            json!(["Claude Code", "Codex", "Other", "new_client"]),
            "{at}: {out:#}"
        );
        let picker = out["picker"].as_array().expect("the picker");
        let texts: Vec<&str> = picker.iter().filter_map(|b| b["text"].as_str()).collect();
        assert_eq!(texts, ["Model", "Alias", "Provider", "Seat", "Client"]);
        for button in picker {
            assert_eq!(button["box"]["top"], picker[0]["box"]["top"], "{at}");
            assert!(
                button["box"]["right"].as_f64() <= out["inner_width"].as_f64(),
                "{at}: {out:#}"
            );
        }
        assert_eq!(out["page_scrolls_sideways"], false, "{at}");
    }
}

/// The answer the route gives in place of `answer` when it reads nothing.
fn unavailable_answer(answer: &Value, code: &str) -> Value {
    json!({
        "schema_version": answer["schema_version"],
        "as_of": null,
        "data": null,
        "unavailable": code,
    })
}

/// A client read that ran out of time says so under its own heading, with no
/// table of another grouping beside it at any repaint; another grouping then
/// draws its table, and going back says it again. Any other failure keeps the
/// general sentence, and the retry the card promises draws the table once a
/// read succeeds. A page the daemon then refuses has stopped for that reason,
/// and says so with the general sentence.
///
/// Mutation checks: return null from trafficRetryingText for every code ->
/// red; return TRAFFIC_READ_TIMED_OUT for every code -> red; keep `data` in
/// resetMovedQuerySources -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_traffic_a_timed_out_client_read_leaves_the_other_groupings_working() {
    const TIMED_OUT: &str = "This range took too long to read; retrying. Try a shorter one";
    const FAILED: &str = "Couldn't read traffic from routectl";
    let good = clients_answer();
    let run = |client: Value, steps: Value, stop: bool| {
        browser::run_scenario(&traffic_scenario(
            "traffic-switch-groupings",
            "traffic",
            &[
                ("routectlTrafficAnswers", json!({ "client": client })),
                ("routectlTrafficSteps", steps),
                ("routectlTrafficStop", json!(stop)),
            ],
        ))
        .result
    };
    let there_and_back = json!([
        ["client", "card"],
        ["provider", "table"],
        ["client", "card"]
    ]);

    let failed = format!("{FAILED}; retrying");
    for (code, sentence) in [("query_timeout", TIMED_OUT), ("db_unavailable", &failed)] {
        let out = run(
            unavailable_answer(&good, code),
            there_and_back.clone(),
            false,
        );

        for step in [0, 2] {
            let view = &out["steps"][step];
            assert_eq!(view["title"], "By client", "{code}: {out:#}");
            assert_eq!(view["rows"], Value::Null, "{code}: {out:#}");
            assert_eq!(view["card"]["lead"], sentence);
            assert_eq!(view["card"]["code"], code);
        }
        let provider = &out["steps"][1];
        assert_eq!(provider["title"], "By provider", "{code}: {out:#}");
        assert_eq!(provider["card"], Value::Null, "{code}: {out:#}");
        assert!(provider["rows"].as_array().is_some_and(|r| !r.is_empty()));
        assert_eq!(
            provider["monospace"], provider["rows"],
            "{code}: provider names are identifiers: {out:#}"
        );
        let seen = out["seen"].as_array().expect("the repaints");
        let of_client = || seen.iter().filter(|s| s["pressed"] == "Client");
        assert!(of_client().count() > 0, "{code}: no repaint was seen");
        for view in of_client() {
            assert_eq!(view["rows"], Value::Null, "{code}: an old table: {view:#}");
        }
    }

    let recovered = run(
        json!([unavailable_answer(&good, "query_timeout"), good]),
        json!([["client", "card"], ["client", "table"]]),
        false,
    );
    assert_eq!(recovered["steps"][1]["card"], Value::Null, "{recovered:#}");
    assert_eq!(recovered["steps"][1]["rows"][0], "Claude Code");
    assert_eq!(recovered["first"]["monospace"], recovered["first"]["rows"]);
    assert_eq!(recovered["steps"][1]["monospace"], json!([]));

    let stopped = run(
        unavailable_answer(&good, "query_timeout"),
        json!([["client", "card"]]),
        true,
    );
    assert_eq!(
        stopped["stopped"]["card"]["lead"],
        format!("{FAILED}; polling has stopped"),
        "{stopped:#}"
    );
}

/// One window size and default text size a panel-layout check runs at.
struct PanelSetup {
    name: &'static str,
    window: &'static str,
    font_px: u32,
}

const PANEL_SETUPS: [PanelSetup; 3] = [
    PanelSetup {
        name: "1440 px, default text",
        window: "--window-size=1440,987",
        font_px: 16,
    },
    PanelSetup {
        name: "720 px, default text",
        window: "--window-size=720,987",
        font_px: 16,
    },
    PanelSetup {
        name: "1440 px, 200% text",
        window: "--window-size=1440,987",
        font_px: 32,
    },
];

/// Groups whose opened rows differ in what they hold: `model-01` has errors
/// and an unknown-lifetime cache write; `model-02` has no errors, a plain
/// write and every timing percentile, each a different figure; `model-03`
/// reported no cache read or write and observed only a median latency;
/// `model-04` reported a cache read and a cache write of zero.
fn mixed_panels_answer() -> Value {
    dense_with(&[
        (
            "model-01",
            json!({
                "cache_write_present": 1,
                "cache_write_tokens": 2_000_000,
                "cache_write_unknown_tokens": 1_234_567,
                "errors": 10,
                "errors_by_class": {"network-error": 3, "rate-limited": 7},
                "ttft_p90_ms": 4700,
                "ttft_p99_ms": 9100,
            }),
        ),
        (
            "model-02",
            json!({
                "cache_write_present": 1,
                "cache_write_tokens": 1_100_000,
                "cache_write_unknown_tokens": 0,
                "errors": 0,
                "errors_by_class": {},
                "ttft_p50_ms": 350,
                "ttft_p90_ms": 1200,
                "ttft_p99_ms": 4100,
                "latency_p50_ms": 2100,
                "latency_p90_ms": 6400,
                "latency_p99_ms": 15_000,
            }),
        ),
        (
            "model-03",
            json!({
                "cache_read_present": 0,
                "cache_read_billed": 0,
                "cache_write_present": 0,
                "cache_write_tokens": 0,
                "errors": 0,
                "errors_by_class": {},
                "ttft_p50_ms": null,
                "ttft_p90_ms": null,
                "ttft_p99_ms": null,
                "latency_p90_ms": null,
                "latency_p99_ms": null,
            }),
        ),
        (
            "model-04",
            json!({
                "cache_read_present": 1,
                "cache_read_billed": 0,
                "cache_write_present": 1,
                "cache_write_tokens": 0,
            }),
        ),
    ])
}

/// The `traffic-panels` run at `setup` with `labels` opened. Positive
/// control: the page ran at the setup's text size.
fn panels_at(setup: &PanelSetup, answer: &Value, labels: &[&str]) -> Value {
    let preferences = json!({ "webkit": { "webprefs": { "default_font_size": setup.font_px } } });
    let keys: Vec<String> = labels.iter().map(|l| id_key(l)).collect();
    let out = browser::run_scenario_in_profile(
        &traffic_scenario(
            "traffic-panels",
            "traffic",
            &[
                ("routectlTrafficAnswers", json!({ "model": answer })),
                ("routectlTrafficOpen", json!(keys)),
            ],
        ),
        &[setup.window],
        &preferences,
    )
    .result;
    assert_eq!(
        out["root_font_px"].as_f64(),
        Some(f64::from(setup.font_px)),
        "{}: {out:#}",
        setup.name
    );
    out
}

fn panel_of<'a>(out: &'a Value, label: &str) -> &'a Value {
    &out["panels"][id_key(label)]
}

fn block_of<'a>(panel: &'a Value, label: &str) -> Option<&'a Value> {
    panel["blocks"]
        .as_array()
        .expect("blocks")
        .iter()
        .find(|b| b["label"] == label)
}

fn pair_of<'a>(panel: &'a Value, term: &str) -> Option<&'a Value> {
    panel["pairs"]
        .as_array()
        .expect("pairs")
        .iter()
        .find(|p| p["term"] == term)
}

/// Every opened Traffic row draws its panel the same way: every key starts
/// at one x and every key cell has one width, so every
/// value starts at one x in every panel, whichever pairs a row has; each
/// block's label sits in the key column and its content at the values'
/// edge. A row whose errors block is left out draws its latency p99 pair at
/// the same x as a row that has one, so a missing value moves nothing
/// sideways. At 720 px and at 200% text the panel stays inside the table's
/// visible width and the page never scrolls sideways. Positive control:
/// `model-01` has the errors block and `model-02` does not, so the panels
/// really differ.
///
/// Mutation checks: give `.deflist .def` the column
/// `grid-template-columns: max-content minmax(0, 1fr)` -> red (keys size to
/// their text, so the value edge moves between panels); drop the
/// `.tablewrap .dpanel` max-width -> red at 720 (the panel runs past the
/// visible table).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_traffic_every_open_row_shares_one_key_column() {
    let answer = mixed_panels_answer();
    for setup in &PANEL_SETUPS {
        let out = panels_at(setup, &answer, &["model-01", "model-02", "model-03"]);
        let at = setup.name;
        assert_eq!(out["page_scrolls_sideways"], false, "{at}: {out:#}");
        let (one, two) = (panel_of(&out, "model-01"), panel_of(&out, "model-02"));
        assert!(
            block_of(one, "Errors").is_some() && block_of(two, "Errors").is_none(),
            "positive control: the panels differ by an errors block: {at}: {out:#}"
        );
        let f = |b: &Value, k: &str| b[k].as_f64().expect("a box edge");
        let visible_right = out["wrap_client_right"].as_f64().expect("a scroller edge");
        let mut value_lefts = Vec::new();
        let mut key_lefts = Vec::new();
        let mut key_widths = Vec::new();
        for label in ["model-01", "model-02", "model-03"] {
            let panel = panel_of(&out, label);
            assert!(
                f(&panel["panel_box"], "right") <= visible_right + 1.0,
                "{at}: `{label}` panel runs past the visible table: {out:#}"
            );
            for pair in panel["pairs"].as_array().expect("pairs") {
                key_lefts.push(f(&pair["term_box"], "left"));
                key_widths.push(f(&pair["term_box"], "right") - f(&pair["term_box"], "left"));
                value_lefts.push(f(&pair["value_box"], "left"));
            }
            for block in panel["blocks"].as_array().expect("blocks") {
                if !block["label_box"].is_null() {
                    key_lefts.push(f(&block["label_box"], "left"));
                    key_widths
                        .push(f(&block["label_box"], "right") - f(&block["label_box"], "left"));
                }
                value_lefts.push(f(&block["body_box"], "left"));
            }
        }
        let spread = |xs: &[f64]| {
            xs.iter().copied().fold(f64::MIN, f64::max)
                - xs.iter().copied().fold(f64::MAX, f64::min)
        };
        assert!(
            spread(&key_lefts) < 1.0,
            "{at}: keys start at different x: {key_lefts:?}"
        );
        assert!(
            spread(&key_widths) < 1.0,
            "{at}: key cells differ in width: {key_widths:?}"
        );
        assert!(
            spread(&value_lefts) < 1.0,
            "{at}: values start at different x: {value_lefts:?}"
        );
        let tail_one = pair_of(one, "Latency p99").expect("a latency p99 pair");
        let tail_two = pair_of(two, "Latency p99").expect("a latency p99 pair");
        for side in ["left", "right"] {
            assert!(
                (f(&tail_one["value_box"], side) - f(&tail_two["value_box"], side)).abs() < 1.0,
                "{at}: the missing errors block moved the latency p99 {side} edge: {out:#}"
            );
        }
    }
}

/// An opened row reads short keys and the approved values: one pair per
/// observed timing percentile, each its own figure, a percentile never
/// observed left out (never a "-"); an errors block only on a row with
/// errors; a cache write pair only for written tokens of unknown lifetime,
/// with their share of the write column's figure. The written total itself
/// is the table's column, so no row repeats it.
///
/// Mutation checks: errorClassBlock drawing an empty block for no errors
/// -> red (`model-02` draws an errors block); timingPairs pushing every
/// percentile unconditionally -> red (`model-03` draws `-` pairs); swap the
/// p90 and p99 values passed for latency -> red (`model-02`).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_traffic_open_row_values_say_only_what_changes_the_number() {
    let out = observe(
        "traffic",
        mixed_panels_answer(),
        &["model-01", "model-02", "model-03", "model-04"],
    );

    let pairs = |label: &str| -> Vec<(String, String)> {
        out["details"][id_key(label)]["pairs"]
            .as_array()
            .unwrap_or_else(|| panic!("pairs of {label}: {out:#}"))
            .iter()
            .map(|p| {
                (
                    p["term"].as_str().expect("a term").to_string(),
                    p["text"].as_str().expect("a value").to_string(),
                )
            })
            .collect()
    };
    let owned = |rows: &[(&str, &str)]| -> Vec<(String, String)> {
        rows.iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect()
    };
    let one = pairs("model-01");
    assert_eq!(
        one[1..3],
        owned(&[("TTFT p90", "4.7 s"), ("TTFT p99", "9.1 s")])[..],
        "{out:#}"
    );
    assert_eq!(
        one[one.len() - 1..],
        owned(&[("Cache write", "1.2M of unknown lifetime (62%)")])[..],
        "{out:#}"
    );
    assert_eq!(
        out["details"][id_key("model-01")]["errors"]["head"],
        "Errors",
        "{out:#}"
    );
    assert_eq!(
        out["details"][id_key("model-02")]["errors"],
        Value::Null,
        "{out:#}"
    );
    assert_eq!(
        pairs("model-02"),
        owned(&[
            ("TTFT p50", "350 ms"),
            ("TTFT p90", "1.2 s"),
            ("TTFT p99", "4.1 s"),
            ("Latency p50", "2.1 s"),
            ("Latency p90", "6.4 s"),
            ("Latency p99", "15.0 s"),
        ]),
        "every percentile, no cache write pair: {out:#}"
    );
    assert_eq!(
        pairs("model-03"),
        owned(&[("Latency p50", "2.0 s")]),
        "only the observed percentile: {out:#}"
    );
    assert!(
        pairs("model-04").iter().all(|(k, _)| k != "Cache write"),
        "a zero write draws no pair: {out:#}"
    );
    let write = out["details"][id_key("model-01")]["pairs"]
        .as_array()
        .expect("pairs")
        .iter()
        .find(|p| p["term"] == "Cache write")
        .expect("a cache write pair");
    assert_eq!(write["term_title"], Value::Null, "{write:#}");
}

/// The keyboard closes an opened row: with its toggle focused, activating it
/// hides the panel and reports the row collapsed, and focus stays on the
/// toggle. Positive control: the panel was open and measured first.
///
/// Mutation check: onRowToggle without its `detailRow.hidden` write -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_traffic_a_focused_toggle_closes_its_panel() {
    let out = panels_at(&PANEL_SETUPS[0], &mixed_panels_answer(), &["model-01"]);

    assert!(
        panel_of(&out, "model-01")["pairs"]
            .as_array()
            .is_some_and(|p| !p.is_empty()),
        "positive control: the panel opened: {out:#}"
    );
    assert_eq!(out["closed"]["hidden"], true, "{out:#}");
    assert_eq!(out["closed"]["expanded"], "false", "{out:#}");
    assert_eq!(out["closed"]["focused"], true, "{out:#}");
}

// ---- the token columns -------------------------------------------------------

/// The token figures a group carries, in column order: input, output, cache
/// read and cache write, None where no row reported the dimension.
type TokenRow = [Option<i64>; 4];

/// Fourteen distinct magnitudes, from a plain count to billions, each drawn
/// as a different text, so text order and number order disagree.
const TOKEN_MAGNITUDES: [i64; 14] = [
    3,
    40,
    512,
    9_000,
    12_000,
    87_500,
    140_000,
    999_000,
    1_500_000,
    2_000_000,
    7_400_000,
    31_000_000,
    480_000_000,
    1_200_000_000,
];

/// Each column ranks the fourteen groups by its own permutation (a stride
/// coprime with fourteen), so any two columns order the rows differently.
const TOKEN_STRIDES: [usize; 4] = [1, 3, 5, 9];

/// Per group, its label and the token figures it carries: every column a
/// different order, `model-14` with no cache read reported and `model-13`
/// with no cache write reported.
fn token_rows() -> Vec<(String, TokenRow)> {
    (0..14_usize)
        .map(|i| {
            let label = format!("model-{:02}", i + 1);
            let mut row: TokenRow =
                TOKEN_STRIDES.map(|stride| Some(TOKEN_MAGNITUDES[(i * stride) % 14]));
            if label == "model-14" {
                row[2] = None;
            }
            if label == "model-13" {
                row[3] = None;
            }
            (label, row)
        })
        .collect()
}

/// The dense answer with each group's token fields set from `token_rows`.
fn token_answer() -> Value {
    let rows = token_rows();
    let set: Vec<(&str, Value)> = rows
        .iter()
        .map(|(label, [input, output, read, write])| {
            (
                label.as_str(),
                json!({
                    "input_tokens": input.unwrap_or(0),
                    "output_tokens": output.unwrap_or(0),
                    "cache_read_billed": read.unwrap_or(0),
                    "cache_read_present": i64::from(read.is_some()),
                    "cache_write_tokens": write.unwrap_or(0),
                    "cache_write_present": i64::from(write.is_some()),
                    "cache_write_unknown_tokens": 0,
                }),
            )
        })
        .collect();
    dense_with(&set)
}

/// The figure a token cell draws: the compact count, or `-` when unreported.
fn token_text(value: Option<i64>) -> String {
    value.map_or_else(|| "-".to_owned(), crate::commands::usage::human_count)
}

/// The sort ids of the four token columns, in column order.
const TOKEN_SORTS: [&str; 4] = ["input", "output", "cacheread", "cachewrite"];

/// The labels in the order a sort on column `col` gives: by the figure,
/// ascending or descending, an unreported figure last both ways.
fn token_order(rows: &[(String, TokenRow)], col: usize, descending: bool) -> Vec<String> {
    let mut sorted: Vec<&(String, TokenRow)> = rows.iter().collect();
    sorted.sort_by(|a, b| match (a.1[col], b.1[col]) {
        (Some(x), Some(y)) if descending => y.cmp(&x),
        (Some(x), Some(y)) => x.cmp(&y),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => a.0.cmp(&b.0),
    });
    sorted.into_iter().map(|(l, _)| l.clone()).collect()
}

/// Input, output, cache read and cache write each sort the rows by their own
/// number, ascending then descending, never by the drawn text, with an
/// unreported figure last both ways; every row draws, in each sort, the four
/// figures its group carries in their own columns, right-aligned, the
/// magnitude in its unit slot, an unreported read or write as a faint `-`.
/// The address names each sort. Positive control: every column orders the
/// rows differently, and the drawn texts in magnitude order are not in text
/// order.
///
/// Mutation check: swap the input and output sort accessors in trafficTable
/// -> red (the input sort follows the output figures).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_traffic_token_columns_sort_by_their_own_numbers() {
    let rows = token_rows();
    let orders: Vec<Vec<String>> = (0..4).map(|c| token_order(&rows, c, false)).collect();
    for (a, b) in [(0, 1), (0, 2), (0, 3), (1, 2), (1, 3), (2, 3)] {
        assert_ne!(orders[a], orders[b], "positive control: columns {a}, {b}");
    }
    let mut texts: Vec<String> = TOKEN_MAGNITUDES
        .iter()
        .map(|n| token_text(Some(*n)))
        .collect();
    let in_magnitude_order = texts.clone();
    texts.sort();
    assert_ne!(
        texts, in_magnitude_order,
        "positive control: text order differs"
    );

    let out = browser::run_scenario(&traffic_scenario(
        "traffic-token-sorts",
        "traffic",
        &[
            ("routectlTrafficAnswers", json!({ "model": token_answer() })),
            ("routectlTrafficSorts", json!(TOKEN_SORTS)),
        ],
    ))
    .result;

    let by_label: std::collections::HashMap<&str, &TokenRow> =
        rows.iter().map(|(l, r)| (l.as_str(), r)).collect();
    for (col, id) in TOKEN_SORTS.iter().enumerate() {
        for (dir, descending) in [("asc", false), ("desc", true)] {
            let seen = &out[*id][dir];
            let at = format!("{id} {dir}");
            assert_eq!(
                seen["hash"],
                format!("#traffic?sort=traffic-groups.{id}.{dir}"),
                "{at}: {seen:#}"
            );
            let drawn = seen["rows"].as_array().expect("rows");
            let labels: Vec<&str> = drawn
                .iter()
                .map(|r| r["label"].as_str().expect("a label"))
                .collect();
            assert_eq!(labels, token_order(&rows, col, descending), "{at}");
            for r in drawn {
                let label = r["label"].as_str().expect("a label");
                let want = by_label[label];
                for (c, cell) in r["tokens"]
                    .as_array()
                    .expect("token cells")
                    .iter()
                    .enumerate()
                {
                    assert_eq!(
                        cell["text"],
                        token_text(want[c]),
                        "{at} {label} col {c}: {r:#}"
                    );
                    assert_eq!(cell["right_aligned"], true, "{at} {label} col {c}: {r:#}");
                    assert_eq!(
                        cell["faint"],
                        want[c].is_none(),
                        "{at} {label} col {c}: {r:#}"
                    );
                    let has_unit = want[c].is_some_and(|n| n >= 10_000);
                    assert_eq!(
                        cell["unit"].is_string(),
                        has_unit,
                        "{at} {label} col {c}: {r:#}"
                    );
                }
            }
        }
    }
}

/// A group whose rows reported a cache read or a cache write of zero draws a
/// faint `0`, kept apart from a group that reported none (a faint `-`).
///
/// Mutation check: cacheReadTokens returning the sum without its presence
/// test -> red (`model-03`'s read reads `0`).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_traffic_a_reported_zero_is_not_an_unreported_figure() {
    let out = observe("traffic", mixed_panels_answer(), &[]);

    let tokens = |label: &str| row(&out, label)["tokens"].clone();
    for (label, read, write) in [("model-03", "-", "-"), ("model-04", "0", "0")] {
        let cells = tokens(label);
        assert_eq!(cells[2]["text"], read, "{label}: {cells:#}");
        assert_eq!(cells[3]["text"], write, "{label}: {cells:#}");
        assert_eq!(cells[2]["faint"], true, "{label}: {cells:#}");
        assert_eq!(cells[3]["faint"], true, "{label}: {cells:#}");
    }
}

/// An address saved while the table had TTFT and latency columns still
/// opens Traffic: the sort is dropped, the address rewritten without it,
/// no header reads sorted and the rows keep the builder's busiest-first
/// order. Positive control: a sort on a column the table has is kept.
///
/// Mutation check: put `'latency'` back into SORT_TABLES -> red (the
/// address keeps the sort).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_traffic_a_saved_timing_sort_falls_back_to_the_unsorted_table() {
    let busiest_first: Vec<String> = (1..=14).rev().map(|n| format!("model-{n:02}")).collect();
    let labels = |out: &Value| -> Vec<String> {
        out["rows"]
            .as_array()
            .expect("rows")
            .iter()
            .map(|r| r["label"].as_str().expect("a label").to_owned())
            .collect()
    };

    for hash in [
        "traffic?sort=traffic-groups.latency.desc",
        "traffic?sort=traffic-groups.ttft.asc",
    ] {
        let out = observe(hash, dense_answer(), &[]);
        assert_eq!(out["hash"], "#traffic", "`{hash}`: {out:#}");
        assert_eq!(out["sorted_headers"], json!([]), "`{hash}`: {out:#}");
        assert_eq!(labels(&out), busiest_first, "`{hash}`: {out:#}");
    }
    let kept = observe(
        "traffic?sort=traffic-groups.input.desc",
        dense_answer(),
        &[],
    );
    assert_eq!(
        kept["hash"], "#traffic?sort=traffic-groups.input.desc",
        "{kept:#}"
    );
    assert_eq!(kept["sorted_headers"], json!(["Input"]), "{kept:#}");
}

/// One window size and default text size a table-width check runs at.
struct WidthSetup {
    name: &'static str,
    window: &'static str,
    font_px: u32,
    must_fit: bool,
}

const WIDTH_SETUPS: [WidthSetup; 4] = [
    WidthSetup {
        name: "720 px, default text",
        window: "--window-size=720,987",
        font_px: 16,
        must_fit: false,
    },
    WidthSetup {
        name: "1024 px, default text",
        window: "--window-size=1024,987",
        font_px: 16,
        must_fit: true,
    },
    WidthSetup {
        name: "1440 px, default text",
        window: "--window-size=1440,987",
        font_px: 16,
        must_fit: true,
    },
    WidthSetup {
        name: "1440 px, 200% text",
        window: "--window-size=1440,987",
        font_px: 32,
        must_fit: false,
    },
];

/// With the widest figures each token column draws (billions, a decimal
/// magnitude), the page never scrolls sideways at 720, 1024 or 1440 px nor
/// at 1440 px with doubled text; at 1024 and 1440 px the whole table fits
/// its card, so nothing scrolls inside it either. Where it does not fit (720
/// px, doubled text), the table scrolls inside its card. Positive control:
/// the page ran at the setup's text size and the card's scroller is
/// measured.
///
/// Mutation check: give `.tablewrap` `overflow-x: visible` -> red at 720
/// (the table widens the page).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_traffic_token_columns_fit_without_page_scroll() {
    let answer = token_answer();
    for setup in &WIDTH_SETUPS {
        let preferences =
            json!({ "webkit": { "webprefs": { "default_font_size": setup.font_px } } });
        let out = browser::run_scenario_in_profile(
            &traffic_scenario(
                "traffic-dense",
                "traffic",
                &[("routectlTrafficAnswers", json!({ "model": answer.clone() }))],
            ),
            &[setup.window],
            &preferences,
        )
        .result;
        let at = setup.name;
        assert_eq!(
            out["root_font_px"].as_f64(),
            Some(f64::from(setup.font_px)),
            "{at}: {out:#}"
        );
        assert!(
            out["wrap_width"].as_f64().is_some_and(|w| w > 0.0),
            "{at}: {out:#}"
        );
        assert_eq!(out["page_scrolls_sideways"], false, "{at}: {out:#}");
        let table = out["table_width"].as_f64().expect("a table width");
        let wrap = out["wrap_width"].as_f64().expect("a scroller width");
        eprintln!("{at}: table {table} px in a {wrap} px card");
        if setup.must_fit {
            assert!(
                table <= wrap,
                "{at}: the table scrolls inside its card: {out:#}"
            );
        }
    }
}

/// The names a day's traffic is grouped under: `(provider, seat, model)`,
/// the last request gone before a model was picked.
const GROUPED_ROWS: [(Option<&str>, Option<&str>, Option<&str>); 6] = [
    (Some("seat-a"), Some("anthropic#a"), Some("sonnet")),
    (Some("seat-b"), Some("anthropic#b"), Some("haiku")),
    (Some("relay"), None, Some("qwen")),
    (Some("bed-east"), None, Some("bed")),
    (Some("keyed"), None, Some("glm")),
    (None, None, None),
];

/// The route's answer by `group_by` over `GROUPED_ROWS`, every group given
/// `ended` requests of each kind its error rate leaves out.
fn grouped_answer(group_by: &str, ended: i64) -> Value {
    let ids: Vec<String> = (0..GROUPED_ROWS.len())
        .map(|i| format!("row-{i}"))
        .collect();
    let seeds: Vec<crate::handlers::status::query::fixture::Seed<'_>> = ids
        .iter()
        .zip(GROUPED_ROWS)
        .map(|(id, (provider, seat, model))| {
            let outcome = model.map_or("client_disconnect", |_| "ok");
            (id.as_str(), 1, "fast", model, provider, seat, outcome, None)
        })
        .collect();
    let mut answer = served_answer(
        crate::handlers::status::panel_fixtures::fixture_config(),
        &seeds,
        &json!({"window": "today", "group_by": group_by}),
    );
    for g in answer["data"]["groups"].as_array_mut().expect("groups") {
        for count in [
            "client_disconnect_total",
            "cancelled_total",
            "not_sent_total",
        ] {
            g["metrics"][count] = json!(ended);
        }
    }
    answer
}

/// By every grouping, with ordinary names and early endings, the whole table
/// fits its card at 1024 and 1440 px, and the page never scrolls sideways.
/// The headings make the room: the cost heading runs over two lines where the
/// table is short of width and stays on one at 1440 px. Control: at 720 px the
/// table is wider than its card, with the cost column in view.
///
/// Mutation check: drop `white-space` from `#traffic-groups thead th` ->
/// red by provider and by seat at 1024 px.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_traffic_every_grouping_fits_its_card() {
    let mut too_wide = Vec::new();
    for dim in routectl_usage::GroupDim::ALL {
        let by = dim.as_str();
        for ended in [0, 128, 12_800] {
            let answer = grouped_answer(by, ended);
            let hash: &'static str = Box::leak(format!("traffic?group={by}").into_boxed_str());
            for setup in &WIDTH_SETUPS {
                let out = browser::run_scenario_in_profile(
                    &traffic_scenario(
                        "traffic-dense",
                        hash,
                        &[("routectlTrafficAnswers", json!({ by: answer }))],
                    ),
                    &[setup.window],
                    &json!({ "webkit": { "webprefs": { "default_font_size": setup.font_px } } }),
                )
                .result;

                let at = format!("by {by}, {ended} of each kind left out, {}", setup.name);
                let table = out["table_width"].as_f64().expect("a table width");
                let wrap = out["wrap_width"].as_f64().expect("a scroller width");
                let lines = out["cost_head_lines"].as_u64().expect("lines");
                eprintln!("WIDTH {at}: table {table} px in a {wrap} px card, heading {lines}");
                assert_eq!(out["page_scrolls_sideways"], false, "{at}: {out:#}");
                assert_eq!(out["cost_head_seen"], true, "{at}: {out:#}");
                if setup.must_fit && table > wrap {
                    too_wide.push(format!("{at}: {table} of {wrap} px"));
                }
                if setup.window.contains("=1440,") && setup.font_px == 16 {
                    assert_eq!(lines, 1, "{at}: {out:#}");
                }
                if setup.window.contains("=720,") {
                    assert!(table > wrap, "control: {at}: {out:#}");
                }
            }
        }
    }
    assert!(too_wide.is_empty(), "{too_wide:#?}");
}

/// The Estimated cost column follows Requests and is inside the table's card
/// before any sideways scroll at every supported width. Control: at 720 px
/// and at 1440 px with 200% text the table does overflow, and Cache hit is
/// out of view.
///
/// Mutation check: move the cost column back before Cache hit in
/// trafficTable and trafficRow -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_traffic_cost_is_in_view_without_scrolling() {
    for setup in &WIDTH_SETUPS {
        let preferences =
            json!({ "webkit": { "webprefs": { "default_font_size": setup.font_px } } });
        let out = browser::run_scenario_in_profile(
            &traffic_scenario("traffic-columns-in-view", "traffic", &[]),
            &[setup.window],
            &preferences,
        )
        .result;

        let at = setup.name;
        assert_eq!(
            out["root_font_px"].as_f64(),
            Some(f64::from(setup.font_px)),
            "{at}"
        );
        assert_eq!(out["scrolled"], 0, "{at}: {out:#}");
        let columns = out["columns"].as_array().expect("columns");
        assert_eq!(columns[2]["label"], "Requests", "{at}: {out:#}");
        assert_eq!(
            columns[3],
            json!({ "label": "Estimated cost", "in_view": true }),
            "{at}: {out:#}"
        );
        let last = columns.last().expect("a last column");
        assert_eq!(last["label"], "Cache hit", "{at}: {out:#}");
        assert_eq!(last["in_view"], setup.must_fit, "{at}: {out:#}");
        assert_eq!(out["overflows"], !setup.must_fit, "{at}: {out:#}");
    }
}
