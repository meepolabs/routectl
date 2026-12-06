// The Models view in a real headless Chrome: one row per upstream model,
// its lanes inside, worst state first, with one cause line over the models
// one attention item names, models no request reached in seven days
// collapsed to one line (nothing collapsed before that read answers, and
// the collapse kept when a refresh of it fails), a model row kept across
// refreshes and a lane changing state, raw state with the attention list
// down, transit wording, and a nickname link that lands on Traffic scoped
// to it. `include!`d into a child module of `page::tests` beside
// `browser`; the scenarios live in page_browser_models_driver.js.

use serde_json::{Value, json};

use crate::handlers::status::panel_fixtures::FIXTURE_NOW_MS;
use crate::handlers::status::ui_case_fixtures::{CaseSource, UiCase};

const MODELS_DRIVER: &str = include_str!("page_browser_models_driver.js");

const MODELS_BUDGET_MS: u64 = 40_000;

/// Serve the driver's FLEET in place of the populated lanes.
const FLEET: &str = "window.routectlModels = { fleet: true };";

/// The FLEET's distinct upstreams.
const FLEET_MODELS: usize = 8;

/// The passthrough hop's three models, each one lane on the hop entry.
const HOP_MODELS: [&str; 3] = ["claude-codex-sol", "claude-codex-terra", "claude-opus-5-5"];

fn populated(name: &'static str, snippets: &'static [&'static str]) -> Value {
    browser::run_scenario(&browser::Scenario {
        name,
        hash: "models",
        snippets,
        budget_ms: MODELS_BUDGET_MS,
    })
    .result
}

fn hop_case(snippets: &'static [&'static str]) -> Value {
    hop_case_named("models-rows", snippets)
}

fn hop_case_named(name: &'static str, snippets: &'static [&'static str]) -> Value {
    case_named(UiCase::PassthroughHop, name, snippets)
}

fn case_named(case: UiCase, name: &'static str, snippets: &'static [&'static str]) -> Value {
    browser::run_case_scenario(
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

/// The page's row id of the model `upstream` in table `table`.
fn model_id(table: &str, upstream: &str) -> String {
    format!("{table}-{}", id_key(upstream))
}

fn ids_in<'a>(result: &'a Value, table: &str) -> Vec<&'a str> {
    drawn(result)
        .iter()
        .filter(|r| r["table"] == table)
        .map(|r| r["id"].as_str().expect("an id"))
        .collect()
}

fn model_row<'a>(result: &'a Value, table: &str, upstream: &str) -> &'a Value {
    let id = model_id(table, upstream);
    drawn(result)
        .iter()
        .find(|r| r["id"] == id.as_str())
        .unwrap_or_else(|| panic!("no `{upstream}` row in {table}: {result:#}"))
}

/// The model rows drawn, in both tables.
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
/// upstream, so they are one model row of three lanes; the busy lane carried
/// a request, so the seats nothing reached stay with it in the main table
/// and nothing folds.
///
/// Mutation checks: fold a model when any lane would (`some` for `every` in
/// modelsGroupIsUnused) -> red (the sonnet model folds); give each lane
/// after a model's first its own group in modelsGroups -> red (the seat
/// lanes become rows of their own and fold).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_one_cause_line_over_the_hop_and_a_used_lane_keeps_its_model() {
    let key = hop_item_key();

    let result = hop_case(&[MODELS_DRIVER]);

    let main: Vec<&Value> = drawn(&result)
        .iter()
        .filter(|r| r["table"] == "models-lanes")
        .collect();
    let causes: Vec<&&Value> = main.iter().filter(|r| r["kind"] == "cause").collect();
    assert_eq!(causes.len(), 1, "{result:#}");
    let cause = causes[0];
    assert_eq!(cause["id"], format!("models-cause-{}", id_key(&key)));
    let text = cause["text"].as_str().expect("cause words");
    assert!(
        text.starts_with("Circuit open on 3 routes, last outcome server error (5xx)"),
        "{text}"
    );
    assert_eq!(cause["count"], "3 lanes");
    let mut expected: Vec<String> = HOP_MODELS
        .iter()
        .map(|upstream| model_id("models-lanes", upstream))
        .collect();
    expected.insert(0, cause["id"].as_str().expect("id").to_owned());
    expected.push(model_id("models-lanes", "claude-sonnet-4-5"));
    assert_eq!(ids_in(&result, "models-lanes"), expected, "{result:#}");
    assert_eq!(result["unused"], Value::Null, "{result:#}");
    let sonnet = model_row(&result, "models-lanes", "claude-sonnet-4-5");
    assert_eq!(sonnet["lane_count"], "3", "{sonnet:#}");
    let labels: Vec<&str> = sonnet["lanes"]
        .as_array()
        .expect("lanes")
        .iter()
        .map(|l| l["label"].as_str().expect("a lane label"))
        .collect();
    assert_eq!(labels, ["busy", "seat-a", "seat-b"], "{sonnet:#}");
    assert_eq!(result["error_cards"], 0, "{result:#}");
}

/// Each model's row toggle is named by its upstream id, the row's title,
/// never by a `#`-joined lane key.
///
/// Mutation check: name the row by its first lane in modelsRow's xrow call
/// -> red (the toggle carries the lane key).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_row_toggles_are_named_by_the_upstream() {
    let result = hop_case(&[MODELS_DRIVER]);

    for upstream in HOP_MODELS {
        let row = model_row(&result, "models-lanes", upstream);
        assert_eq!(row["upstream"], upstream, "{row:#}");
        assert_eq!(
            row["toggle_name"],
            format!("Details for {upstream}"),
            "{row:#}"
        );
    }
}

/// While the seven-day per-model read has not answered, no model collapses:
/// the fleet draws all its models in the main table and no unused line.
/// Positive control: once the read answers, two of them fold.
///
/// Mutation check: return an empty set instead of null from
/// modelsUsedNicknames while the read is not live -> red (the unused models
/// collapse).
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

    let held_models = models_of(&held);
    assert_eq!(held_models.len(), FLEET_MODELS, "{held:#}");
    assert!(
        held_models.iter().all(|r| r["table"] == "models-lanes"),
        "{held:#}"
    );
    assert_eq!(held["unused"], Value::Null, "{held:#}");
    assert_eq!(
        answered["unused"], "2 models with no request in the last 7 days",
        "{answered:#}"
    );
}

/// A failed refresh of the seven-day per-model read keeps the fold: the
/// collapsed line stays the same open node, and an unused model expanded
/// inside it stays the same open row, after the first failure and after the
/// next round.
///
/// Mutation check: return null from modelsUsedNicknames unless the read is
/// live -> red (the failure unfolds every lane and replaces the row).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_a_failed_lanes_refresh_keeps_the_collapsed_models() {
    let result = populated("models-stale-fold", &[FLEET, MODELS_DRIVER]);

    let before = &result["before"];
    assert_eq!(
        before["unused"], "2 models with no request in the last 7 days",
        "{result:#}"
    );
    for (at, obs) in [
        ("before", before),
        ("failed_once", &result["failed_once"]),
        ("next_round", &result["next_round"]),
    ] {
        for flag in [
            "same_fold",
            "fold_open",
            "same_node",
            "connected",
            "in_fold",
            "open",
        ] {
            assert_eq!(obs[flag], true, "`{flag}` broke at {at}: {result:#}");
        }
    }
    assert_eq!(before["failed"], 0, "{result:#}");
    assert!(
        result["failed_once"]["failed"].as_u64() >= Some(1),
        "the lanes QUERY failed: {result:#}"
    );
    assert_eq!(
        result["next_round"]["unused"], before["unused"],
        "{result:#}"
    );
}

/// An expanded model row is the same node, still open, across two refreshes
/// whose transit count moved, and the count shows each round's value.
///
/// Mutation check: key a model row by `upstream` plus its checked count in
/// modelsRow -> red (the node is replaced when the count moves).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_a_lane_row_is_kept_across_two_refreshes() {
    let result = populated("models-kept", &[MODELS_DRIVER]);

    let rounds = result["rounds"].as_array().expect("rounds observed");
    assert_eq!(rounds.len(), 2, "{result:#}");
    let obs: Vec<&Value> = std::iter::once(&result["baseline"]).chain(rounds).collect();
    for (i, o) in obs.iter().enumerate() {
        for flag in ["same_node", "connected", "open"] {
            assert_eq!(o[flag], true, "`{flag}` broke at {i}: {o:#}");
        }
    }
    for pair in obs.windows(2) {
        assert_ne!(pair[0]["figure"], pair[1]["figure"], "{obs:#?}");
    }
    let detail = obs[2]["detail"].as_str().expect("detail text");
    for part in ["Capabilities", "Changed fields", "field_00", "other fields"] {
        assert!(detail.contains(part), "`{part}` in the detail: {detail}");
    }
}

/// With the attention list unavailable every lane still draws with its raw
/// state, each cause line says the cause is not available, and the view
/// shows no error card.
///
/// Mutation check: read `SOURCES.attention.data.items` directly in
/// modelsSection -> red (the section draws its error card).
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
    let lines_of =
        |upstream: &str| strs(&model_row(&result, "models-lanes", upstream)["state_lines"]);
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
/// cleared, shows how long ago, read from the attention list's recovered
/// item; with no recovered item it shows nothing of the kind. The populated
/// fixture's sonnet model has one ok lane and one whose seat is unusable,
/// so the read uses the passthrough hop's ok busy model.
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
        model_row(r, "models-lanes", "claude-sonnet-4-5")["state"]
            .as_str()
            .map(str::to_owned)
            .expect("the busy model")
    };
    assert_eq!(busy(&result), "okrecovered 7 min ago", "{result:#}");
    assert_eq!(busy(&control), "ok", "{control:#}");
}

/// Transit reads exact counts beside the responses checked, summed over a
/// model's lanes on its row and per lane inside, a faint dash on a row
/// nothing was checked on (a lane block leaves the pair out), and never says
/// error, loss or rate. A model's
/// only lane never repeats the count its row already shows. The sonnet model
/// is a measured lane (2 of 5) and an unmeasured seat; glm one lane, 0 of 1.
///
/// Mutation check: drop the `checked <= 0` arm of modelsTransitText -> red.
/// Positive control: a measured lane reads its counts, and its panel lists
/// its fields.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_transit_reads_counts_or_unmeasured_and_never_a_failure_word() {
    let result = populated("models-rows", &[MODELS_DRIVER]);

    let details: Vec<&str> = result["detail_texts"]
        .as_array()
        .expect("detail texts")
        .iter()
        .map(|t| t.as_str().expect("text"))
        .collect();
    let sonnet = model_row(&result, "models-lanes", "claude-sonnet-4-5");
    let glm_row = model_row(&result, "models-lanes", "glm-5");
    let transit_of = |lane: &Value| {
        lane["pairs"]["Changed in transit"]
            .as_str()
            .unwrap_or("")
            .to_owned()
    };
    let sonnet_lanes = sonnet["lanes"].as_array().expect("lanes");
    let shown = [
        sonnet["transit_name"].as_str().unwrap_or("").to_owned(),
        transit_of(&sonnet_lanes[0]),
        transit_of(&sonnet_lanes[1]),
        glm_row["transit_name"].as_str().unwrap_or("").to_owned(),
    ];
    assert_eq!(
        shown,
        ["2 of 5", "2 of 5", "", "0 of 1"],
        "the unmeasured seat's lane leaves its pair out: {result:#}"
    );
    assert_eq!(details.len(), 2, "one panel per model: {result:#}");
    let glm = details
        .iter()
        .find(|t| t.contains("compat"))
        .expect("the glm panel");
    assert!(
        !glm.contains("0 of 1"),
        "a single lane repeats its row's count: {glm}"
    );
    assert!(
        details.iter().any(|t| t.contains("field_00")),
        "positive control: the measured lane's panel lists its fields: {details:?}"
    );
    let failure = |t: &str| {
        let lower = t.to_ascii_lowercase();
        ["error", "loss", "rate"].iter().any(|w| lower.contains(w))
    };
    for text in shown
        .iter()
        .map(String::as_str)
        .chain(details.iter().copied())
    {
        assert!(!failure(text), "transit text `{text}` names a failure");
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
    let report = browser::run_scenario(&browser::Scenario {
        name: "models-link",
        hash: "models",
        snippets: &[MODELS_DRIVER],
        budget_ms: MODELS_BUDGET_MS,
    });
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
/// which is empty on most mornings, becomes the seven days the fold reads;
/// any other range the operator picked is kept as it is.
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
        let result = browser::run_scenario(&browser::Scenario {
            name: "models-link-hrefs",
            hash,
            snippets: &[MODELS_DRIVER],
            budget_ms: MODELS_BUDGET_MS,
        })
        .result;

        let hrefs: Vec<&str> = result["hrefs"]
            .as_array()
            .expect("hrefs")
            .iter()
            .map(|h| h.as_str().expect("an href"))
            .collect();
        assert!(!hrefs.is_empty(), "`{hash}`: {result:#}");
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
        let state = model_row(&live, "models-lanes", upstream)["state"]
            .as_str()
            .expect("state text");
        assert_eq!(state, "1 circuit open", "{upstream} under the cause line");
        let state = model_row(&down, "models-lanes", upstream)["state"]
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
        let state = model_row(&result, "models-lanes", &upstream)["state"]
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

/// State is the first data column, after the row toggle, then the model,
/// its lane count, its refusals and its changed-in-transit sum. Read from
/// the main table's header row.
///
/// Mutation check: move `C('State')` after `R('Model')` in MODELS_COLUMNS
/// -> red.
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_state_is_the_first_column() {
    let result = populated("models-rows", &[MODELS_DRIVER]);

    assert_eq!(
        result["headers"],
        serde_json::json!([
            "Details",
            "State",
            "Model",
            "Lanes",
            "Refuses",
            "Changed in transit"
        ]),
        "{result:#}"
    );
}

/// The models sit in one card titled like the section, and the line the
/// unused models collapse to sits in that card under the table.
///
/// Mutation check: return the bare fragment instead of `card(...)` from
/// modelsCard -> red (no card around the table).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_the_models_sit_in_a_card() {
    let result = populated("models-rows", &[FLEET, MODELS_DRIVER]);

    assert_eq!(
        result["card"],
        serde_json::json!({ "title": "Model lanes", "holds_unused": true }),
        "{result:#}"
    );
    let hint = result["hint"].as_str().expect("the card hint");
    assert!(
        hint.starts_with("changed in transit since daemon start, "),
        "{result:#}"
    );
    assert!(!hint.contains("current state"), "{result:#}");
}

/// A capability row reads plain words for the capability and verdict
/// tokens the panel sends: a verdict in the word map reads as its words
/// (`broken` -> `refused`, `unknown` -> `not yet seen`), and any other token
/// reads as itself with its underscores spaced: a non-string token reads as
/// its string, and a prefixed token (a `field` path, a `beta` flag) keeps
/// its prefix. The raw tokens stay at the head of the row's tooltip, and a
/// refusal keeps its own mark. A capability with no result yet is a row like
/// the others. A tooltip leaves out a routing action of `none`. No chip is
/// drawn anywhere on the view.
///
/// Mutation checks: drop `unknown` from MODELS_VERDICT_WORDS -> red
/// (`forced tool choice` reads `unknown`); drop the underscore replacement
/// from modelsSpacedToken -> red (the unknown token keeps its underscores);
/// drop `broken` from MODELS_VERDICT_WORDS -> red (`web search` reads
/// `broken`); drop `String` from modelsSpacedToken -> red (no `7` row);
/// strip a leading `<word>:` in modelsSpacedToken -> red (the prefixed rows
/// lose their prefix); pass `false` for `isUnsupported` in modelsRefusalRow
/// -> red (the refusal is unmarked).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_capability_rows_read_plain_words() {
    // The field prefix is assembled at run time on both sides: the literal
    // is owned by one router module, and a scan forbids it elsewhere.
    let result = populated(
        "models-rows",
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

    let caps = result["caps"].as_array().expect("capability rows");
    let cap = |name: &str, verdict: &str| {
        caps.iter()
            .find(|c| c["name"] == name && c["verdict"] == verdict)
            .unwrap_or_else(|| panic!("a `{name}` / `{verdict}` row: {caps:#?}"))
    };
    for (case, name, verdict, title) in [
        (
            "an unknown token",
            "next gen tool",
            "half known",
            "next_gen_tool - half_known".to_owned(),
        ),
        (
            "a non-string token",
            "7",
            "works",
            "7 - verified".to_owned(),
        ),
        (
            "a field path",
            field_name.as_str(),
            "works",
            format!("{field_token} - verified"),
        ),
        (
            "a beta flag",
            beta_key.as_str(),
            "maybe ignored",
            format!("{beta_key} - suspect"),
        ),
    ] {
        let found = cap(name, verdict);
        assert_eq!(
            found["title"], title,
            "{case}: the action `none` is left out"
        );
    }
    let unseen = cap("forced tool choice", "not yet seen");
    assert!(
        unseen["title"]
            .as_str()
            .is_some_and(|t| t.starts_with("forced_tool_choice - unknown")),
        "{unseen:#}"
    );
    let refusal = caps
        .iter()
        .find(|c| {
            c["title"]
                .as_str()
                .is_some_and(|t| t.starts_with("web_search - broken"))
        })
        .unwrap_or_else(|| panic!("the web_search refusal row: {caps:#?}"));
    assert_eq!(refusal["name"], "web search", "{refusal:#}");
    assert_eq!(refusal["verdict"], "refused", "{refusal:#}");
    assert_eq!(refusal["unsupported"], true, "{refusal:#}");
    for c in caps {
        for part in ["name", "verdict"] {
            let text = c[part].as_str().expect("row text");
            assert!(!text.contains('_'), "a raw token on a row: {c:#}");
            assert_ne!(text, "unknown", "an unknown result reads raw: {c:#}");
        }
    }
    assert_eq!(result["chips"], 0, "no chip on the view: {result:#}");
}

const CAPS_EXTRA: &str = "window.routectlModels = { extraCapabilities: [\
     { capability: 'a_much_longer_capability_name', verdict: 'verified' },\
     { capability: 'x', verdict: 'broken' }] };";

/// Every opened lane draws its own capabilities block, one capability per
/// row in two aligned columns: each row on its own line, every row's name
/// cell ending at one right edge and every verdict starting at one left
/// edge past it, at the size of the changed-fields list of the same panel.
/// A capability name is words, so it is in the UI sans; a field path is
/// copied, so it is in monospace. Inside the block no chip draws and no
/// comma joins capabilities.
/// Positive control: the names differ in length (the longest is three times
/// the shortest), and the multi-lane model's lanes each hold one block.
///
/// Mutation checks: give each `.models-cap` its own two columns
/// (`grid-template-columns: max-content max-content` for `subgrid`) -> red
/// (the name edges differ); draw the capabilities as `.hchips` again -> red;
/// drop the `font-family` from `.models-cap-name` -> red (the `code`
/// element falls back to the browser's monospace).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_capabilities_are_one_aligned_row_each_per_lane() {
    let result = populated("models-caps", &[CAPS_EXTRA, MODELS_DRIVER]);

    let lanes = result["lanes"].as_array().expect("lane panels");
    assert!(lanes.len() >= 3, "several lanes opened: {result:#}");
    let px = |v: &Value, part: &str, side: &str| {
        v[part][side]
            .as_f64()
            .unwrap_or_else(|| panic!("{part}.{side}: {v:#}"))
    };
    let mut saw_paths = false;
    for lane in lanes {
        assert_eq!(lane["cap_blocks"], 1, "one block per lane: {lane:#}");
        assert_eq!(lane["chips"], 0, "{lane:#}");
        assert_eq!(lane["commas"], 0, "{lane:#}");
        let rows = lane["caps"].as_array().expect("capability rows");
        assert!(rows.len() >= 3, "{lane:#}");
        let lengths: Vec<usize> = rows
            .iter()
            .map(|r| r["name"].as_str().map_or(0, str::len))
            .collect();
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
            assert_eq!(rows[0]["font_size"], paths[0]["font_size"], "{lane:#}");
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
    let ids: std::collections::BTreeSet<&str> = lanes
        .iter()
        .map(|l| l["id"].as_str().expect("a lane id"))
        .collect();
    assert_eq!(
        ids.len(),
        lanes.len(),
        "each lane its own panel: {result:#}"
    );
}

/// A nickname link reads at regular weight with no underline at rest,
/// though its row-header cell is bold; keyboard focus underlines it and
/// draws the 2px focus ring.
///
/// Mutation checks: drop `font-weight: 400;` from `.models-link` -> red
/// (600, the cell's weight); drop `text-decoration: none;` -> red
/// (underlined at rest); drop `.models-link:focus-visible` from the
/// underline rule -> red (no underline on focus).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_nickname_links_are_light_at_rest() {
    let link = populated("models-link-look", &[MODELS_DRIVER]);

    assert_eq!(link["cell_weight"], "600", "positive control: {link:#}");
    assert_eq!(link["weight"], "400", "{link:#}");
    assert_eq!(link["decoration"], "none", "{link:#}");
    assert_eq!(link["focus_visible"], true, "{link:#}");
    assert_eq!(link["focus_decoration"], "underline", "{link:#}");
    assert_eq!(link["focus_outline"], "solid 2px", "{link:#}");
}

/// A model with no refusal and none of whose lanes was checked draws a
/// faint dash in Refuses and in Changed in transit, and a screen reader is
/// handed the word: Chrome's computed name reads `none` and `unmeasured`. A
/// measured model keeps its counts as drawn. Positive control: the busy
/// model's cells are the ones read (both absent), and its state reads `ok`.
///
/// Mutation checks: append the word as plain text instead of hidden text in
/// modelsAbsent -> red (the shown text is the word); drop the hidden word
/// -> red (the name is `-`).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_an_absent_value_draws_a_dash_and_reads_its_word() {
    let result = hop_case(&[MODELS_DRIVER]);

    let busy = model_row(&result, "models-lanes", "claude-sonnet-4-5");
    assert_eq!(busy["state"], "ok", "{busy:#}");
    assert_eq!(busy["refuses"], "-", "{busy:#}");
    assert_eq!(busy["refuses_name"], "none", "{busy:#}");
    assert_eq!(busy["transit"], "-", "{busy:#}");
    assert_eq!(busy["transit_name"], "unmeasured", "{busy:#}");

    let measured = populated("models-rows", &[MODELS_DRIVER]);
    let counted = models_of(&measured)
        .into_iter()
        .find(|r| r["transit"] == "2 of 5")
        .unwrap_or_else(|| panic!("a measured lane: {measured:#}"));
    assert_eq!(counted["transit_name"], "2 of 5", "{counted:#}");
}

const HOP_SCREEN: &str = "--window-size=1024,900";

fn hop_reach() -> Value {
    browser::run_case_scenario_with(
        &browser::Scenario {
            name: "models-reach",
            hash: "models",
            snippets: &[MODELS_DRIVER],
            budget_ms: MODELS_BUDGET_MS,
        },
        browser::CaseServed {
            source: CaseSource::open(UiCase::PassthroughHop, FIXTURE_NOW_MS, "127.0.0.1:8787"),
            now_ms: Some(FIXTURE_NOW_MS),
        },
        &[HOP_SCREEN],
    )
    .result
}

fn px(v: &Value, part: &str, side: &str) -> f64 {
    v[part][side]
        .as_f64()
        .unwrap_or_else(|| panic!("no {part}.{side}: {v:#}"))
}

/// At 1024 px on the passthrough hop, whose lanes refuse nothing and are
/// unmeasured, the whole table fits its card: the Changed in transit header
/// and every model's transit cell end inside the scroller, which has
/// nothing to scroll, and each absent value draws in the faint color.
/// Positive control: the window is 1024 px and the columns read are the
/// named ones.
///
/// Mutation checks: draw `unmeasured` as a word again in modelsTransitCell
/// -> red (four faint dashes, not eight); raise the `.models-table`
/// min-width past the card -> red (the models scroll sideways); drop
/// `mag-zero` from modelsAbsent -> red (a dash in the cell color).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_changed_in_transit_fits_the_card_at_1024() {
    let out = hop_reach();

    assert_eq!(out["inner_width"], 1024, "{out:#}");
    assert_eq!(out["refuses_header"], "Refuses", "{out:#}");
    assert_eq!(out["transit_header"], "Changed in transit", "{out:#}");
    let wrap_right = px(&out, "wrap", "right");
    assert!(
        px(&out, "transit", "right") <= wrap_right + 1.0,
        "Changed in transit is past the card: {out:#}"
    );
    let cells = out["transit_cells"].as_array().expect("transit cells");
    assert_eq!(cells.len(), 4, "four models: {out:#}");
    for cell in cells {
        let right = cell["right"].as_f64().expect("a cell edge");
        assert!(
            right <= wrap_right + 1.0,
            "a transit cell is past the card: {out:#}"
        );
    }
    assert!(
        out["wrap_scroll"].as_f64() <= out["wrap_client"].as_f64().map(|c| c + 1.0),
        "the lanes scroll sideways at 1024 px: {out:#}"
    );
    let colors = out["absent_colors"].as_array().expect("absent colors");
    assert_eq!(colors.len(), 8, "{out:#}");
    for color in colors {
        assert_eq!(color, &out["faint"], "{out:#}");
    }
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

/// Every opened model, in either table, draws its lanes the same way: each
/// lane's provider label starts at one x with one key-cell width and its
/// panel at one x, and inside every lane each key and each list label starts
/// at one x, whether the lane has changed fields or not. At 720 px, 1440 px
/// and 200% text every panel stays inside the visible table (a wide lane
/// list scrolls inside its card) and the page never scrolls sideways.
/// Positive control: one lane has a changed-fields list and another has
/// none, and one model opens onto two lanes.
///
/// Mutation check: give `.dpanel-block` the column `max-content` in place of
/// the key width -> red (the label column sizes to each lane's entry name).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_every_open_lane_shares_one_key_column() {
    for (at, window, font_px) in MODELS_PANEL_SETUPS {
        let out = models_panels_at(window, font_px);
        assert_eq!(out["page_scrolls_sideways"], false, "{at}: {out:#}");
        let panels = out["panels"].as_array().expect("panels");
        let lanes: Vec<&Value> = panels
            .iter()
            .flat_map(|p| p["lanes"].as_array().expect("lanes"))
            .collect();
        let lists = |l: &Value| -> Vec<String> {
            l["blocks"]
                .as_array()
                .expect("blocks")
                .iter()
                .map(|b| b["label"].as_str().unwrap_or("").to_string())
                .collect()
        };
        assert!(
            lanes
                .iter()
                .any(|l| lists(l) == ["Changed fields", "Capabilities"])
                && lanes.iter().any(|l| lists(l) == ["Capabilities"])
                && panels
                    .iter()
                    .any(|p| p["lanes"].as_array().is_some_and(|l| l.len() == 2)),
            "positive control: {at}: {out:#}"
        );
        let visible_right = out["wrap_client_right"].as_f64().expect("a scroller edge");
        let (mut lane_lefts, mut lane_widths, mut lane_bodies) = (vec![], vec![], vec![]);
        let (mut inner_lefts, mut inner_bodies) = (vec![], vec![]);
        for panel in panels {
            if panel["table"] == "models-lanes" {
                assert!(
                    edge(&panel["panel_box"], "right") <= visible_right + 1.0,
                    "{at}: a panel runs past the visible table: {panel:#}"
                );
            }
        }
        for lane in &lanes {
            let label = &lane["label_box"];
            lane_lefts.push(edge(label, "left"));
            lane_widths.push(edge(label, "right") - edge(label, "left"));
            lane_bodies.push(edge(&lane["body_box"], "left"));
            for key in lane["keys"].as_array().expect("keys") {
                inner_lefts.push(edge(key, "left"));
            }
            for block in lane["blocks"].as_array().expect("blocks") {
                inner_lefts.push(edge(&block["label_box"], "left"));
                inner_bodies.push(edge(&block["body_box"], "left"));
            }
        }
        assert!(
            spread(&lane_lefts) < 1.0,
            "{at}: lane labels at {lane_lefts:?}"
        );
        assert!(
            spread(&lane_widths) < 1.0,
            "{at}: lane label widths {lane_widths:?}"
        );
        assert!(
            spread(&lane_bodies) < 1.0,
            "{at}: lane panels at {lane_bodies:?}"
        );
        assert!(
            spread(&inner_lefts) < 1.0,
            "{at}: lane keys at {inner_lefts:?}"
        );
        assert!(
            spread(&inner_bodies) < 1.0,
            "{at}: lane lists at {inner_bodies:?}"
        );
    }
}

/// The two model tables (models with traffic, models with no request) draw
/// every column at the same x with the same width, whatever each holds, on
/// the fleet at 1440 px, whose fold holds two models. Positive control: both
/// tables are drawn with the same headers, and each opened a panel.
///
/// Mutation check: drop the `models-table` class modelsTable adds -> red
/// (each table sizes its columns to its own cells).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_both_lane_tables_share_column_positions() {
    let out = browser::run_scenario_with(
        &browser::Scenario {
            name: "models-panels",
            hash: "models",
            snippets: &[FLEET, MODELS_DRIVER],
            budget_ms: MODELS_BUDGET_MS,
        },
        &["--window-size=1440,987"],
    )
    .result;
    for table in ["models-lanes", "models-unused-models"] {
        assert!(
            out["panels"]
                .as_array()
                .expect("panels")
                .iter()
                .any(|p| p["table"] == table && !p["panel_box"].is_null()),
            "positive control: `{table}` opened a panel: {out:#}"
        );
    }

    let lanes = out["headers"]["lanes"].as_array().expect("lane headers");
    let unused = out["headers"]["unused"]
        .as_array()
        .unwrap_or_else(|| panic!("the unused table is drawn: {out:#}"));
    assert_eq!(lanes.len(), unused.len(), "{out:#}");
    for (a, b) in lanes.iter().zip(unused) {
        assert_eq!(a["text"], b["text"], "{out:#}");
        for k in ["left", "width"] {
            assert!(
                (edge(a, k) - edge(b, k)).abs() < 1.0,
                "`{}` {k} differs: {a:#} vs {b:#}",
                a["text"]
            );
        }
    }
}

/// The sizes a Models word check runs at, and whether the dense case's
/// columns fit the card there: they do at 1024 and 1440 px, not at 720 px,
/// and at 1440 px with 200% text either may hold.
const MODELS_WORD_SETUPS: [(&str, &str, u32, Option<bool>); 4] = [
    (
        "720 px, default text",
        "--window-size=720,987",
        16,
        Some(false),
    ),
    (
        "1024 px, default text",
        "--window-size=1024,987",
        16,
        Some(true),
    ),
    (
        "1440 px, default text",
        "--window-size=1440,987",
        16,
        Some(true),
    ),
    ("1440 px, 200% text", "--window-size=1440,987", 32, None),
];

/// The longest model id of the dense case: a Bedrock id, in the fold.
const DENSE_LONGEST_ID: &str = "anthropic.claude-sonnet-4-5-20250929-v1:0";

/// A Models table scroller's content width against the width it shows.
fn scroller_widths(out: &Value, which: &str, at: &str) -> (u64, u64) {
    let s = &out[which];
    let read = |k: &str| {
        s[k].as_u64()
            .unwrap_or_else(|| panic!("{at}: no {which}.{k}: {out:#}"))
    };
    (read("scroll_width"), read("client_width"))
}

/// On the dense case, with every model open, no capability name, verdict,
/// model id, nickname or changed-field path on Models is split across two
/// lines inside a word, in the closed rows or in the opened lanes: a name
/// or a verdict moves to a new line only at a space, a model id only after
/// a dot or a colon (never at a hyphen), a path only after a slash or an
/// underscore. A split is read per character: two neighbouring characters,
/// neither a space nor an allowed break, whose boxes sit on different
/// lines. Both tables scroll inside their card (the scroller's overflow is
/// auto or scroll) and the page never scrolls sideways; at 1024 and 1440 px
/// the columns fit, so neither table can scroll at all, and at 720 px the
/// lane table does, with the longest id drawn whole inside its scroller's
/// reach. Positive control: every kind is drawn (the closed row of the pool
/// model refuses three capabilities, the opened lanes list them all, seat-1
/// lists its changed paths) and the longest id is the Bedrock one.
///
/// Mutation checks: drop `white-space: nowrap` from `.models-piece` -> red
/// (a model id splits at a hyphen); put `overflow-wrap: anywhere` back on
/// `.models-cap-name` and drop the `.models-col-refuses` width -> red (a
/// capability splits); size the Model column by the whole id again in
/// modelsColumnChars -> red (the lane table scrolls at 1024 px); drop the
/// `- 1px` from the `.models-col-transit` width -> red (the lane table
/// scrolls by a pixel); set the scroller's `overflow-x` to `hidden` -> red;
/// draw a path as one text with `overflow-wrap: anywhere` again -> red (a
/// path splits inside a word at 720 px).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_words_wrap_only_at_spaces_on_the_dense_case() {
    for (at, window, font_px, fits) in MODELS_WORD_SETUPS {
        let preferences = json!({ "webkit": { "webprefs": { "default_font_size": font_px } } });
        let out = browser::run_case_scenario_in_profile(
            &browser::Scenario {
                name: "models-words",
                hash: "models",
                snippets: &[MODELS_DRIVER],
                budget_ms: MODELS_BUDGET_MS,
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
        assert!(
            out["closed_refuses_lists"].as_u64() >= Some(1),
            "positive control: {at}: a closed row refuses something: {out:#}"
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
        let right = longest["right_in_scroller"]
            .as_f64()
            .expect("its right edge");
        let reach = longest["scroller_scroll_width"]
            .as_f64()
            .expect("its reach");
        assert!(
            right <= reach + 1.0,
            "{at}: the longest id is cut at {right} past {reach}: {out:#}"
        );
        for which in ["lanes_scroller", "unused_scroller"] {
            let overflow = &out[which]["overflow_x"];
            assert!(
                overflow == "auto" || overflow == "scroll",
                "{at}: {which} clips what does not fit: {out:#}"
            );
            let (scroll, client) = scroller_widths(&out, which, at);
            match fits {
                Some(true) => assert_eq!(scroll, client, "{at}: {which} scrolls: {out:#}"),
                Some(false) if which == "lanes_scroller" => assert!(
                    scroll > client,
                    "premise: {at}: the lane table fits, so in-card scroll is unexercised: {out:#}"
                ),
                _ => {}
            }
        }
    }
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

/// One row per model: no upstream is on two rows of a table nor in both
/// tables, and every lane is reachable under its model's row, labelled by
/// its entry, in lane order. Models sort worst lane state first, a token the
/// page has no words for ranking worst, then by upstream, except that haiku
/// gathers under the cause line fable opened; the two models no lane of
/// which carried a request fold, and opus, whose passthrough lane did, stays
/// whole in the main table though its seats did not.
///
/// Mutation checks: group by `lane` in modelsGroups -> red (20 rows, not
/// 8); fold a model when any lane would (`some` for `every` in
/// modelsGroupIsUnused) -> red (fable, haiku and opus fold); rank an unknown
/// token as ok (MODELS_UNKNOWN_RANK = 0) -> red (claude-mystery sorts after
/// claude-next).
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
            "`{upstream}` on two rows: {result:#}"
        );
    }
    assert_eq!(models.len(), FLEET_MODELS, "{result:#}");
    for (upstream, entry, _) in FLEET_LANES {
        let row = models
            .iter()
            .find(|r| r["upstream"] == upstream)
            .unwrap_or_else(|| panic!("no `{upstream}` row: {result:#}"));
        let labels: Vec<&str> = row["lanes"]
            .as_array()
            .expect("lanes")
            .iter()
            .map(|l| l["label"].as_str().expect("a lane label"))
            .collect();
        assert!(labels.contains(&entry), "{upstream} lacks {entry}: {row:#}");
        let mut sorted = labels.clone();
        sorted.sort_unstable();
        assert_eq!(labels, sorted, "{upstream}: lanes by lane: {row:#}");
        assert_eq!(
            row["lane_count"],
            FLEET_LANES
                .iter()
                .filter(|l| l.0 == upstream)
                .count()
                .to_string(),
            "{row:#}"
        );
    }
    let main: Vec<&str> = models
        .iter()
        .filter(|r| r["table"] == "models-lanes")
        .map(|r| r["upstream"].as_str().expect("an upstream"))
        .collect();
    assert_eq!(
        main,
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
    let folded: Vec<&str> = models
        .iter()
        .filter(|r| r["table"] == "models-unused-models")
        .map(|r| r["upstream"].as_str().expect("an upstream"))
        .collect();
    assert_eq!(folded, ["claude-sonnet-5", "gemini-3-pro"], "{result:#}");
    assert_eq!(
        result["unused"], "2 models with no request in the last 7 days",
        "{result:#}"
    );
}

/// The six-lane fable model, two ok lanes beside a broken seat, a rate
/// limit, an unknown state token and an open passthrough breaker: its closed
/// row counts each state that is not ok, worst first, the unknown token raw,
/// and no ok lane; a lane no cause line names (the unknown token, the rate
/// limit) is named under its state's count. It sums its lanes' transit (8
/// of 8 and 1 of 2). The Models tab badge and Doctor's lane figure both
/// equal the fleet's lanes not ok, counted over raw lanes, and Doctor's
/// problem count is its distinct causes.
///
/// Mutation checks: count the badge over grouped rows (modelProblemLanes
/// counting modelsGroups(rows) whose rank is above ok) -> red (4, not 7);
/// show only the worst state on the closed row (`counts.slice(0, 1)` in
/// modelsGroupState) -> red; never name an unlisted lane (drop the
/// modelsUnlistedLane append) -> red (no `anthropic-d` line).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_a_mixed_model_names_every_lane_not_ok_and_counts_stay_lanes() {
    let result = fleet(FLEET);

    let fable = model_row(&result, "models-lanes", "claude-fable-5-2");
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
    assert_eq!(fable["lane_count"], "6", "{fable:#}");
    assert_eq!(fable["transit"], "9 of 10", "{fable:#}");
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
/// lane. The five-lane opus opens onto five lane blocks, each with its own
/// state, nickname link scoped to its own entry, account, refusals and
/// transit; its row is `ok`. The one-lane codex model keeps its nickname
/// link on the row, and its one lane block repeats none of what the row
/// shows. Haiku's row names its broken passthrough lane and nothing else.
/// The gemini lane, on its provider entry's own key, names no account: the
/// block's title already names the entry (codex and pt show the account).
///
/// A lane block leaves out a pair with no value: no refusal, no
/// `refuses`; nothing checked in transit, no `changed in transit`; so no
/// pair reads `-`. A lane with a refusal, or with responses checked, keeps
/// the pair.
///
/// Mutation checks: pass `false` for `isOnly` in modelsDetail (always draw
/// every pair) -> red (codex's lane repeats its state and the rest); make
/// modelsUsesOwnKey return false -> red (gem lists `#gem`); push `refuses`
/// or `changed in transit` unconditionally in modelsLaneDetail -> red (a
/// `-` pair); never push `refuses` -> red (the fleetRefusal lane has none).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_five_lanes_one_lane_and_one_broken_lane() {
    let result = fleet(FLEET);

    let opus = model_row(&result, "models-lanes", "claude-opus-5-5");
    assert_eq!(opus["state"], "ok", "{opus:#}");
    assert_eq!(opus["lane_count"], "5", "{opus:#}");
    assert_eq!(opus["transit"], "1 of 7", "{opus:#}");
    assert!(
        opus["names"].as_array().is_some_and(Vec::is_empty),
        "the links sit on each lane: {opus:#}"
    );
    let lanes = opus["lanes"].as_array().expect("lanes");
    assert_eq!(lanes.len(), 5, "{opus:#}");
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
        assert!(!keys.contains(&"Refuses"), "no refusal, no pair: {lane:#}");
        let measured = lane["label"] == "anthropic-a" || lane["label"] == "pt";
        assert_eq!(
            keys.contains(&"Changed in transit"),
            measured,
            "transit only where checked: {lane:#}"
        );
        assert!(
            lane["pairs"]
                .as_object()
                .expect("pairs")
                .values()
                .all(|v| v != "-"),
            "no dash pair: {lane:#}"
        );
        assert_eq!(lane["pairs"]["State"], "ok", "{lane:#}");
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
    let refused_opus = model_row(&refused, "models-lanes", "claude-opus-5-5");
    let refused_pt = refused_opus["lanes"]
        .as_array()
        .expect("lanes")
        .iter()
        .find(|l| l["label"] == "pt")
        .expect("the passthrough lane");
    assert_eq!(
        refused_pt["pairs"]["Refuses"], "web search refused",
        "positive control: a lane with a refusal shows it: {refused_pt:#}"
    );

    let codex = model_row(&result, "models-lanes", "gpt-5.6-sol");
    assert_eq!(codex["lane_count"], "1", "{codex:#}");
    let names: Vec<&str> = codex["names"]
        .as_array()
        .expect("names")
        .iter()
        .map(|n| n["text"].as_str().expect("a name"))
        .collect();
    assert_eq!(names, ["codex-sol"], "{codex:#}");
    let only = &codex["lanes"][0];
    assert_eq!(only["label"], "codex", "{codex:#}");
    let keys: Vec<&String> = only["pairs"].as_object().expect("pairs").keys().collect();
    assert_eq!(keys, ["Account"], "{codex:#}");

    let haiku = model_row(&result, "models-lanes", "claude-haiku-5-5");
    assert_eq!(strs(&haiku["state_lines"]), ["1 circuit open"], "{haiku:#}");

    let gem = model_row(&result, "models-unused-models", "gemini-3-pro");
    let own = &gem["lanes"][0];
    assert_eq!(own["label"], "gem", "{gem:#}");
    assert!(
        own["pairs"]
            .as_object()
            .is_some_and(serde_json::Map::is_empty),
        "a lane on its entry's own key names no account: {gem:#}"
    );
}

/// Two models share an account cause and a route cause. Each cause draws
/// one line, before the first model one of its lanes is in, and keeps its
/// lane count over the raw lanes; fable, whose lanes carry both, sits under
/// them and its closed row names both lanes; haiku, whose broken lane
/// shares the route cause, gathers under that line ahead of claude-mystery.
/// Fable's closed row counts both lanes' states.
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
        .filter(|r| r["table"] == "models-lanes")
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
    let fable = model_row(&result, "models-lanes", "claude-fable-5-2");
    let lines = strs(&fable["state_lines"]);
    assert!(lines.contains(&"1 credential unusable"), "{fable:#}");
    assert!(lines.contains(&"1 circuit open"), "{fable:#}");
}

/// The opened opus row is the same node, still open, across two refreshes,
/// the first of which serves one of its seats as credential_unusable: the
/// row moves up by severity (from fifth to fourth in the main table, past
/// claude-next), counts the broken seat and, as no cause line lists it,
/// names it.
///
/// Mutation check: key the model row by its rank plus upstream in modelsRow
/// -> red (the node is replaced when the state moves).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_an_open_model_stays_open_as_a_lane_changes_state() {
    let result = populated("models-fleet-moves", &[FLEET, MODELS_DRIVER]);

    let rounds = result["rounds"].as_array().expect("rounds observed");
    assert_eq!(rounds.len(), 2, "{result:#}");
    let obs: Vec<&Value> = std::iter::once(&result["baseline"]).chain(rounds).collect();
    for (i, o) in obs.iter().enumerate() {
        for flag in ["same_node", "connected", "open"] {
            assert_eq!(o[flag], true, "`{flag}` broke at {i}: {o:#}");
        }
    }
    assert_eq!(obs[0]["index"], 4, "{result:#}");
    assert_eq!(obs[0]["state"], "ok", "{result:#}");
    for o in &obs[1..] {
        assert_eq!(o["index"], 3, "moved up by severity: {o:#}");
        assert_eq!(o["state"], "1 credential unusableanthropic-b", "{o:#}");
    }
}

/// Every id drawn inside the opened model rows is unique, and each lane
/// panel's id is built from its model's row id and its lane key. A model
/// served two lanes on one key, or a lane whose changed count passes its
/// checked count, draws the section's error card in place of a table.
///
/// Mutation checks: drop the lane checkRowKeys call in modelsDetail -> red
/// (the duplicate lane draws); drop the `changed > checked` test in
/// modelsCheckRow -> red (the bad count draws).
#[test]
#[ignore = "drives a system headless Chrome"]
fn page_browser_models_row_and_lane_keys_stay_unique() {
    let result = fleet(FLEET);

    let ids = strs(&result["detail_ids"]);
    let unique: std::collections::BTreeSet<&str> = ids.iter().copied().collect();
    assert_eq!(unique.len(), ids.len(), "{ids:?}");
    let fable_row = model_id("models-lanes", "claude-fable-5-2");
    let fable = model_row(&result, "models-lanes", "claude-fable-5-2");
    for lane in fable["lanes"].as_array().expect("lanes") {
        let entry = lane["label"].as_str().expect("a label");
        assert_eq!(
            lane["id"],
            format!(
                "{fable_row}-lane-{}",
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
        assert_eq!(out["tables"], 0, "{case}: {out:#}");
    }
    let control = populated("models-fault", &[FLEET, MODELS_DRIVER]);
    assert_eq!(control["error_cards"], 0, "positive control: {control:#}");
}

/// A six-lane model, two breakers retrying beside three logged-out seats and
/// one ok seat, each lane listed by an active attention item of its own: the
/// closed row's State cell is one count per state, worst first (`3
/// credential unusable`, then `2 retrying`), naming no lane, and each of the
/// five lanes is named by its own cause line, one lane each, without
/// opening the row. Positive control: the retrying lanes come first by lane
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

    let mixed = model_row(&result, "models-lanes", "claude-mixed");
    assert_eq!(mixed["lane_count"], "6", "{mixed:#}");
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
