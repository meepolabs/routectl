//! The review cases are what the panels' own builders make of each case's
//! state, and each case carries the facts it exists to show.

use serde_json::{Value, json};

use super::super::panel_fixtures::FIXTURE_NOW_MS;
use super::{CaseSource, UiCase};

const LISTEN: &str = "127.0.0.1:8787";

fn aggregate(case: UiCase) -> Value {
    CaseSource::open(case, FIXTURE_NOW_MS, LISTEN).aggregate(FIXTURE_NOW_MS)
}

fn panel<'a>(aggregate: &'a Value, name: &str) -> &'a Value {
    let env = &aggregate["panels"][name];
    assert_eq!(env["unavailable"], Value::Null, "`{name}`: {env:#}");
    &env["data"]
}

fn accounts(aggregate: &Value) -> Vec<&Value> {
    panel(aggregate, "accounts")["accounts"]
        .as_array()
        .expect("an account list")
        .iter()
        .collect()
}

fn item_kinds(aggregate: &Value) -> Vec<&str> {
    panel(aggregate, "attention")["items"]
        .as_array()
        .expect("an item list")
        .iter()
        .map(|item| item["kind"].as_str().expect("a kind"))
        .collect()
}

fn seat_query(source: &CaseSource) -> Value {
    source
        .query(br#"{"window":"today","group_by":"seat"}"#, FIXTURE_NOW_MS)
        .expect("a seat-grouped answer")
}

/// Every panel of every case is available, and each case's token names it.
#[test]
fn every_case_serves_every_panel_available() {
    for case in UiCase::ALL {
        let agg = aggregate(case);

        for name in ["health", "config", "doctor", "accounts", "attention"] {
            panel(&agg, name);
        }
        assert_eq!(UiCase::from_token(case.token()), Some(case));
    }
    assert_eq!(UiCase::from_token("no-such-case"), None);
}

/// The empty case: no request anywhere, every configured credential listed,
/// none of them a subscription, and nothing needs attention.
#[test]
fn the_empty_case_has_no_traffic_and_no_subscription() {
    let source = CaseSource::open(UiCase::Empty, FIXTURE_NOW_MS, LISTEN);
    let agg = source.aggregate(FIXTURE_NOW_MS);

    let rows = accounts(&agg);
    let names: Vec<&str> = rows
        .iter()
        .map(|r| r["account"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["#anthropic", "#bed", "#compat"]);
    assert!(rows.iter().all(|r| r["subscription"] == false), "{rows:#?}");
    assert_eq!(seat_query(&source)["data"]["totals"]["requests"], 0);
    assert!(seat_query(&source)["data"]["earliest_ms"].is_null());
    assert!(item_kinds(&agg).is_empty(), "{:?}", item_kinds(&agg));
    assert_eq!(panel(&agg, "config")["source"]["listen_addr"], LISTEN);
}

/// The one-seat case: one subscription account in one pool of one, with
/// readings and traffic of its own.
#[test]
fn the_one_seat_case_is_one_pool_of_one() {
    let source = CaseSource::open(UiCase::OneSeat, FIXTURE_NOW_MS, LISTEN);
    let agg = source.aggregate(FIXTURE_NOW_MS);

    let rows = accounts(&agg);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["pools"], serde_json::json!(["main"]));
    assert_eq!(rows[0]["subscription"], true);
    assert_eq!(rows[0]["windows"].as_array().map(Vec::len), Some(2));
    let pools = panel(&agg, "health")["pools"].clone();
    assert_eq!(pools[0]["configured"], 1, "{pools:#}");
    assert_eq!(pools[0]["eligible"], 1, "{pools:#}");
    let groups = seat_query(&source)["data"]["groups"].clone();
    assert_eq!(groups[0]["account"], "anthropic#main", "{groups:#}");
    assert_eq!(groups[0]["metrics"]["requests"], 2, "{groups:#}");
}

/// Each pool the health panel counts: `(pool, configured, eligible)`.
fn pool_counts(aggregate: &Value) -> Vec<(String, u64, u64)> {
    rows_of(panel(aggregate, "health"), "pools")
        .iter()
        .map(|p| {
            (
                p["pool"].as_str().expect("a pool").to_string(),
                p["configured"].as_u64().expect("a configured count"),
                p["eligible"].as_u64().expect("an eligible count"),
            )
        })
        .collect()
}

/// Each seat's `(rank, reason)` in the case's one ranking, by account.
fn standings(aggregate: &Value) -> Vec<(String, Value, String)> {
    let pools = panel(aggregate, "accounts")["placement"]["pools"]
        .as_array()
        .expect("a ranking list")
        .clone();
    assert_eq!(pools.len(), 1, "{pools:#?}");
    pools[0]["seats"]
        .as_array()
        .expect("seats")
        .iter()
        .map(|seat| {
            (
                seat["account"].as_str().expect("an account").to_string(),
                seat["rank"].clone(),
                seat["reason"].as_str().expect("a reason").to_string(),
            )
        })
        .collect()
}

/// The paced case: six seats in one pool, every one ranked on pace, the
/// two with the same reading tied first, and a seventh seat alone in pool
/// `standby`. Only `c` reports a seven-day window beside the five-hour one
/// the pool's six share.
#[test]
fn the_paced_case_ranks_every_seat_on_pace() {
    let agg = aggregate(UiCase::PacedPool);
    let lengths = |account: &str| -> Vec<u64> {
        let row = accounts(&agg)
            .into_iter()
            .find(|r| r["account"] == account)
            .unwrap_or_else(|| panic!("no `{account}` row"));
        rows_of(row, "windows")
            .iter()
            .map(|w| w["length_secs"].as_u64().expect("a length"))
            .collect()
    };

    assert_eq!(
        standings(&agg),
        [
            ("anthropic#a".to_string(), json!(1), "pace".to_string()),
            ("anthropic#b".to_string(), json!(1), "pace".to_string()),
            ("anthropic#c".to_string(), json!(2), "pace".to_string()),
            (
                "anthropic#team_research_west".to_string(),
                json!(3),
                "pace".to_string()
            ),
            (
                "anthropic#northbound_lab".to_string(),
                json!(3),
                "pace".to_string()
            ),
            ("anthropic#f".to_string(), json!(3), "pace".to_string()),
        ]
    );
    let pools: Vec<(&Value, &Value)> = accounts(&agg)
        .iter()
        .map(|r| (&r["account"], &r["pools"]))
        .collect();
    assert_eq!(
        pools,
        [
            (&json!("anthropic#a"), &json!(["seats"])),
            (&json!("anthropic#b"), &json!(["seats"])),
            (&json!("anthropic#c"), &json!(["seats"])),
            (&json!("anthropic#f"), &json!(["seats"])),
            (&json!("anthropic#northbound_lab"), &json!(["seats"])),
            (&json!("anthropic#sp"), &json!(["standby"])),
            (&json!("anthropic#team_research_west"), &json!(["seats"])),
        ]
    );
    assert_eq!(lengths("anthropic#a"), [18_000]);
    assert_eq!(lengths("anthropic#b"), [18_000]);
    assert_eq!(lengths("anthropic#c"), [18_000, 604_800]);
    for account in [
        "anthropic#team_research_west",
        "anthropic#northbound_lab",
        "anthropic#f",
    ] {
        assert_eq!(lengths(account), [18_000], "{account}");
    }
    assert_eq!(
        pool_counts(&agg),
        [("seats".to_string(), 6, 6), ("standby".to_string(), 1, 1)]
    );
}

/// The five-seat case ranks each seat as its reading stands: the roomier
/// read seat first, the unstarted one second, the nearly used one low on
/// room, and the stale and never-read seats last.
#[test]
fn the_five_seat_case_ranks_each_seat_by_its_reading() {
    let agg = aggregate(UiCase::FiveSeatPool);

    assert_eq!(
        standings(&agg),
        [
            ("anthropic#s1".to_string(), json!(1), "pace".to_string()),
            ("anthropic#s2".to_string(), json!(3), "low_room".to_string()),
            (
                "anthropic#s3".to_string(),
                json!(4),
                "stale_reading".to_string()
            ),
            (
                "anthropic#s4".to_string(),
                json!(4),
                "no_reading".to_string()
            ),
            (
                "anthropic#s5".to_string(),
                json!(2),
                "unstarted".to_string()
            ),
        ]
    );
}

/// The five-seat case: five accounts in one pool, two carrying traffic and
/// three idle, among them a seat never read and a stale reading.
#[test]
fn the_five_seat_case_has_idle_seats_reading_their_state() {
    let source = CaseSource::open(UiCase::FiveSeatPool, FIXTURE_NOW_MS, LISTEN);
    let agg = source.aggregate(FIXTURE_NOW_MS);

    let rows = accounts(&agg);
    assert_eq!(rows.len(), 5);
    assert!(
        rows.iter()
            .all(|r| r["pools"] == serde_json::json!(["seats"]))
    );
    let report = |account: &str| {
        rows.iter()
            .find(|r| r["account"] == account)
            .unwrap_or_else(|| panic!("no `{account}` row"))["report"]
            .clone()
    };
    assert_eq!(report("anthropic#s4"), "no_reading");
    assert_eq!(report("anthropic#s3"), "windows");
    let answer = seat_query(&source);
    let traffic: Vec<&str> = answer["data"]["groups"]
        .as_array()
        .expect("groups")
        .iter()
        .map(|g| g["account"].as_str().expect("an account"))
        .collect();
    assert_eq!(traffic.len(), 2, "{traffic:?}");
    assert!(traffic.contains(&"anthropic#s1") && traffic.contains(&"anthropic#s2"));
    assert!(item_kinds(&agg).contains(&"account_near_limit"));
}

/// The logged-out case: the seat reads unusable with the builder's plain
/// cause and the login fix, and the list holds one `account_unusable` item
/// for it; the pool reads one of two usable.
#[test]
fn the_logged_out_case_lists_an_unusable_item_with_its_fix() {
    let agg = aggregate(UiCase::LoggedOut);

    let out = accounts(&agg)
        .into_iter()
        .find(|r| r["account"] == "anthropic#b")
        .expect("the logged-out row")
        .clone();
    assert_eq!(out["credential"]["state"], "unusable");
    assert_eq!(out["credential"]["cause"], "Not logged in, for 40 min");
    assert_eq!(
        out["credential"]["fix"],
        "routectl login anthropic --label b"
    );
    let items = panel(&agg, "attention")["items"].clone();
    let unusable: Vec<&Value> = items
        .as_array()
        .expect("items")
        .iter()
        .filter(|i| i["kind"] == "account_unusable")
        .collect();
    assert_eq!(unusable.len(), 1, "{items:#}");
    assert_eq!(unusable[0]["account"], "anthropic#b");
    assert_eq!(unusable[0]["fix"], out["credential"]["fix"]);
    assert_eq!(panel(&agg, "health")["pools"][0]["eligible"], 1);
}

/// The poll case lists a `usage_poll_failing` item naming the poll's last
/// result; the one-seat case, the same seat polling cleanly, lists none.
#[test]
fn the_poll_case_lists_a_failing_usage_poll() {
    let agg = aggregate(UiCase::PollFailing);

    let item = panel(&agg, "attention")["items"]
        .as_array()
        .expect("items")
        .iter()
        .find(|i| i["kind"] == "usage_poll_failing")
        .cloned()
        .unwrap_or_else(|| panic!("no poll item: {:?}", item_kinds(&agg)));
    assert_eq!(item["raw_token"], "usage_poll_failing (http)");
    assert_eq!(item["account"], "anthropic#main");
    assert!(
        !item_kinds(&aggregate(UiCase::OneSeat)).contains(&"usage_poll_failing"),
        "control: a seat polling cleanly lists no poll item"
    );
}

/// The passthrough-hop case: the three open routes on one entry fold into
/// one `provider_failing` item, every hop lane carries that item's key and
/// comes before the healthy lanes, and the models panel lists the busy lane
/// and both pool seat lanes without a cause.
#[test]
fn the_hop_case_names_its_three_lanes_under_one_cause() {
    let agg = aggregate(UiCase::PassthroughHop);

    let folds: Vec<&Value> = panel(&agg, "attention")["items"]
        .as_array()
        .expect("items")
        .iter()
        .filter(|item| item["kind"] == "provider_failing")
        .collect();
    assert_eq!(folds.len(), 1, "{:?}", item_kinds(&agg));
    assert!(
        !item_kinds(&agg).contains(&"route_circuit_open"),
        "the folded routes have no item of their own"
    );
    let key = &folds[0]["key"];
    let rows = panel(&agg, "models")["rows"].as_array().expect("rows");
    let lanes: Vec<&str> = rows
        .iter()
        .map(|r| r["lane"].as_str().expect("lane"))
        .collect();
    assert_eq!(
        lanes,
        [
            "passthrough#claude-codex-sol",
            "passthrough#claude-codex-terra",
            "passthrough#claude-opus-5-5",
            "busy#claude-sonnet-4-5",
            "seat-a#claude-sonnet-4-5",
            "seat-b#claude-sonnet-4-5",
        ]
    );
    for row in &rows[..3] {
        assert_eq!(&row["cause_key"], key, "{row}");
        assert_eq!(row["state"], "breaker_open", "{row}");
    }
    for row in &rows[3..] {
        assert!(row["cause_key"].is_null(), "{row}");
    }
}

fn rows_of<'a>(data: &'a Value, key: &str) -> &'a Vec<Value> {
    data[key]
        .as_array()
        .unwrap_or_else(|| panic!("no `{key}` list"))
}

/// The dense case's doctor report, from the real section producers: about
/// a hundred passes over many sections with the `cache markers` summary
/// and its evaluated panel, and warnings and a failure in three or more
/// sections. Mutation check: drop the cache section from the offline
/// report's sections -> red (no `cache markers` pass, no panel counts).
#[test]
fn the_dense_case_doctor_reads_a_whole_report() {
    let agg = aggregate(UiCase::Dense);
    let report = &panel(&agg, "doctor")["report"];
    let findings = rows_of(report, "findings");

    let with = |status: &str| -> Vec<&Value> {
        findings.iter().filter(|f| f["status"] == status).collect()
    };
    assert!(with("Pass").len() >= 90, "{} passes", with("Pass").len());
    let pass_sections: std::collections::BTreeSet<&str> = with("Pass")
        .iter()
        .map(|f| f["section"].as_str().expect("a section"))
        .collect();
    for section in [
        "inventory",
        "config",
        "pricing",
        "knobs",
        "tuning",
        "cache",
        "pools",
        "auth",
    ] {
        assert!(pass_sections.contains(section), "no `{section}` pass");
    }
    let flagged: std::collections::BTreeSet<&str> = with("Warn")
        .iter()
        .chain(with("Fail").iter())
        .map(|f| f["section"].as_str().expect("a section"))
        .collect();
    assert!(flagged.len() >= 3, "{flagged:?}");
    assert_eq!(with("Fail").len(), 1, "{:#?}", with("Fail"));
    let markers = with("Pass")
        .into_iter()
        .find(|f| f["section"] == "cache" && f["name"] == "cache markers")
        .expect("a `cache markers` pass");
    assert!(
        markers["detail"]
            .as_str()
            .is_some_and(|d| d.starts_with("3 lanes evaluated")),
        "{markers}"
    );
    let counts = &report["panels"]["cache_markers"];
    assert_eq!(counts["state"], "evaluated", "{counts}");
    assert_eq!(
        (
            &counts["ignoring"],
            &counts["clear"],
            &counts["insufficient"]
        ),
        (&Value::from(1), &Value::from(1), &Value::from(1)),
        "{counts}"
    );
}

/// The dense case's pool: five seats with a five-hour and a seven-day
/// window each, one near its limit, one at it, a window not started and a
/// stale reading; the placement ranks three seats, holds one back as low
/// on room, and leaves the two unusable seats unranked.
#[test]
fn the_dense_case_pool_mixes_usage_and_holds_one_seat_back() {
    let agg = aggregate(UiCase::Dense);
    let seats: Vec<&Value> = accounts(&agg)
        .into_iter()
        .filter(|r| r["pools"] == serde_json::json!(["seats"]))
        .collect();
    let used = |w: &Value| w["used"].as_f64().expect("a used fraction");

    assert_eq!(seats.len(), 5);
    for seat in &seats {
        let lengths: Vec<&Value> = rows_of(seat, "windows")
            .iter()
            .map(|w| &w["length_secs"])
            .collect();
        assert_eq!(
            lengths,
            [&Value::from(18_000), &Value::from(604_800)],
            "{seat}"
        );
    }
    let windows: Vec<&Value> = seats.iter().flat_map(|s| rows_of(s, "windows")).collect();
    assert!(
        windows.iter().any(|w| used(w) >= 1.0),
        "a window at its limit"
    );
    assert!(
        windows.iter().any(|w| used(w) > 0.9 && used(w) < 1.0),
        "a window near its limit"
    );
    assert!(
        windows.iter().any(|w| used(w) == 0.0),
        "a window not started"
    );
    assert!(
        windows.iter().any(|w| w["stale"] == true),
        "a stale reading"
    );
    let ranking = &panel(&agg, "accounts")["placement"]["pools"][0]["seats"];
    let reasons: Vec<(&Value, &str)> = ranking
        .as_array()
        .expect("seats")
        .iter()
        .map(|s| (&s["rank"], s["reason"].as_str().expect("a reason")))
        .collect();
    let ranked_on_pace = reasons.iter().filter(|r| r.1 == "pace").count();
    assert_eq!(ranked_on_pace, 2, "{reasons:?}");
    assert!(
        reasons.contains(&(&Value::from(3), "low_room")),
        "{reasons:?}"
    );
    let unranked = reasons.iter().filter(|r| r.0.is_null()).count();
    assert_eq!(unranked, 2, "{reasons:?}");
    assert_eq!(
        pool_counts(&agg),
        [("seats".to_string(), 5, 3), ("standby".to_string(), 1, 1)]
    );
}

/// The dense case's Models rows: the pool's upstream on seven lanes (the
/// five seats, the `standby` pool's one and the relay) in three states, a
/// seat lane changed in transit on at least ten paths, most first, and learned capabilities on
/// three seats in every verdict the Models view words.
#[test]
fn the_dense_case_models_show_seven_lanes_transit_and_capabilities() {
    let agg = aggregate(UiCase::Dense);
    let rows = rows_of(panel(&agg, "models"), "rows");
    let on_pool: Vec<&Value> = rows
        .iter()
        .filter(|r| r["upstream"] == "claude-sonnet-4-5")
        .collect();

    assert_eq!(on_pool.len(), 7, "{on_pool:#?}");
    let states: std::collections::BTreeSet<&str> = on_pool
        .iter()
        .map(|r| r["state"].as_str().expect("a state"))
        .collect();
    assert_eq!(
        states.into_iter().collect::<Vec<_>>(),
        ["breaker_retrying", "credential_unusable", "ok"]
    );
    let unusable = on_pool
        .iter()
        .filter(|r| r["state"] == "credential_unusable")
        .count();
    assert_eq!(unusable, 2);
    let transit = &on_pool
        .iter()
        .find(|r| r["lane"] == "seat-1#claude-sonnet-4-5")
        .expect("the transit lane")["transit"];
    let counts: Vec<u64> = rows_of(transit, "top_paths")
        .iter()
        .map(|p| p["count"].as_u64().expect("a count"))
        .collect();
    assert!(counts.len() >= 10, "{transit}");
    assert!(counts.windows(2).all(|w| w[0] > w[1]), "{counts:?}");
    let verdicts: std::collections::BTreeSet<(&str, &str)> = on_pool
        .iter()
        .flat_map(|r| rows_of(r, "capabilities"))
        .map(|c| {
            let lane = c["capability"].as_str().expect("a capability");
            (lane, c["verdict"].as_str().expect("a verdict"))
        })
        .collect();
    for verdict in ["verified", "broken", "unknown", "forced_unsupported"] {
        assert!(
            verdicts.iter().any(|v| v.1 == verdict),
            "no `{verdict}`: {verdicts:?}"
        );
    }
    let learned_seats = on_pool
        .iter()
        .filter(|r| {
            rows_of(r, "capabilities")
                .iter()
                .any(|c| c["verdict"] == "verified")
        })
        .count();
    assert_eq!(learned_seats, 3);
}

/// The dense case's prices: most from the shipped table with its date,
/// one model's own `[models.X.pricing]`, derived one-hour writes and an
/// unpriced model.
#[test]
fn the_dense_case_prices_name_every_source() {
    let agg = aggregate(UiCase::Dense);
    let models = rows_of(panel(&agg, "config"), "models");
    let prices: Vec<&Value> = models.iter().flat_map(|m| rows_of(m, "prices")).collect();
    let from = |source: &str| prices.iter().filter(|p| p["source"] == source).count();

    assert_eq!(models.len(), 31, "{} models", models.len());
    assert!(from("shipped") > prices.len() / 2, "{prices:#?}");
    assert!(
        prices
            .iter()
            .filter(|p| p["source"] == "shipped")
            .all(|p| p["table_date"].is_string()),
        "every shipped price names its table date"
    );
    for source in ["model-config", "derived", "unknown"] {
        assert!(from(source) > 0, "no `{source}` price");
    }
}

/// The dense case's traffic: groups for its ten served models on nine
/// providers, each token column ordering them its own way, spread
/// first-token and latency medians, errors, and priced, subscription and
/// unpriced groups.
#[test]
fn the_dense_case_traffic_sorts_differently_by_each_column() {
    let source = CaseSource::open(UiCase::Dense, FIXTURE_NOW_MS, LISTEN);
    let by_model = source
        .query(br#"{"window":"today","group_by":"model"}"#, FIXTURE_NOW_MS)
        .expect("a model-grouped answer");
    let by_provider = source
        .query(
            br#"{"window":"today","group_by":"provider"}"#,
            FIXTURE_NOW_MS,
        )
        .expect("a provider-grouped answer");
    let groups = rows_of(&by_model["data"], "groups");
    let order = |field: &str| -> Vec<&str> {
        let mut sorted: Vec<&Value> = groups.iter().collect();
        sorted.sort_by_key(|g| std::cmp::Reverse(g["metrics"][field].as_i64().unwrap_or(0)));
        sorted
            .iter()
            .map(|g| g["label"].as_str().expect("a label"))
            .collect()
    };
    let distinct = |field: &str| -> std::collections::BTreeSet<i64> {
        groups
            .iter()
            .filter_map(|g| g["metrics"][field].as_i64())
            .collect()
    };

    assert_eq!(groups.len(), 10, "{} model groups", groups.len());
    assert_eq!(rows_of(&by_provider["data"], "groups").len(), 9);
    let columns = [
        "input_tokens",
        "output_tokens",
        "cache_read_billed",
        "cache_write_tokens",
    ];
    for field in columns {
        assert_eq!(distinct(field).len(), groups.len(), "`{field}` ties");
    }
    let orders: std::collections::BTreeSet<Vec<&str>> =
        columns.iter().map(|field| order(field)).collect();
    assert_eq!(orders.len(), columns.len(), "two columns sort alike");
    for field in ["ttft_p50_ms", "latency_p50_ms"] {
        assert!(distinct(field).len() >= 6, "`{field}` is not spread");
    }
    let errors: i64 = groups
        .iter()
        .map(|g| g["metrics"]["errors"].as_i64().unwrap_or(0))
        .sum();
    assert!(errors >= 3, "{errors} errors");
    let statuses: std::collections::BTreeSet<&str> = groups
        .iter()
        .map(|g| g["metrics"]["cost_status"].as_str().expect("a status"))
        .collect();
    for status in ["priced", "subscription", "unpriced"] {
        assert!(statuses.contains(status), "no {status} group: {statuses:?}");
    }
}
