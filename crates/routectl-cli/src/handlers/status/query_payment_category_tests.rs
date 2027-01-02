//! What one unchanged ledger reports, through `routectl usage` and
//! `/status/query`, as the configuration around it changes.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use arc_swap::ArcSwap;
use axum::body::{Body, to_bytes};
use axum::http::Request as HttpRequest;
use routectl_router::prices::PriceBook;
use routectl_router::{Auth, Config, Format, ModelEntry, ProviderEntry, Router};
use routectl_usage::{CredentialSource, GroupDim, GroupKey, QueryMetrics, open};
use serde_json::{Value, json};
use tower::ServiceExt;

use super::*;
use crate::commands::pricing::PriceSnapshot;
use crate::commands::usage::{UsageArgs, WindowReport, build_window_reports, render_report};
use crate::handlers::ingress_handle::usage_row_evidence_tests::{
    Ledger, ledger_of_a_switched_provider,
};
use crate::handlers::status::{DaemonMeta, StatusState};
use crate::server::AppState;

const KEY_REF: &str = "env://P_KEY";

/// A group's request count and input tokens.
type Figures = (i64, i64);

fn price_book(ledger: &Path) -> PriceBook {
    PriceBook::new(ledger.with_file_name("prices.json"))
}

/// The `/status/query` answer over all time.
async fn endpoint(ledger: &Path, config: &Config, dim: GroupDim) -> Value {
    let router = Router::new(Arc::new(config.clone()));
    let app = AppState::for_test(Arc::new(ArcSwap::from_pointee(router)));
    let mut status = StatusState::from_app(&app, None, DaemonMeta::for_test());
    status.usage_db_path = ledger.to_path_buf();
    status.prices = Arc::new(price_book(ledger));
    let body = format!(
        r#"{{"window":"all","group_by":"{}","bucket":"day"}}"#,
        dim.as_str()
    );
    let request = HttpRequest::builder()
        .method("QUERY")
        .uri("/status/query")
        .header("content-type", "application/json")
        .body(Body::from(body))
        .expect("request");
    let response = super::super::status_router()
        .with_state(Arc::new(status))
        .oneshot(request)
        .await
        .expect("infallible");
    let bytes = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    let json: Value = serde_json::from_slice(&bytes).expect("json");
    assert!(json["unavailable"].is_null(), "{json}");
    json
}

/// `routectl usage --all --detail` over the ledger.
fn cli_report(ledger: &Path, config: &Config, dim: GroupDim) -> WindowReport {
    let args = UsageArgs {
        window: WindowFlag::All,
        since: None,
        until: None,
        by: Some(dim),
        detail: true,
        db: None,
    };
    let mut db = open(ledger).expect("open ledger");
    build_window_reports(
        &mut db,
        config,
        &PriceSnapshot::pin(&price_book(ledger)),
        &args,
        &LocalZone::utc(),
        OffsetDateTime::now_utc(),
    )
    .expect("usage report")
    .remove(0)
}

/// The groups of [`cli_report`], by label.
fn cli(ledger: &Path, config: &Config, dim: GroupDim) -> BTreeMap<String, QueryMetrics> {
    cli_report(ledger, config, dim)
        .groups
        .into_iter()
        .map(|row| (row.label, row.metrics))
        .collect()
}

fn key() -> ProviderEntry {
    ProviderEntry::anthropic_api(KEY_REF)
}

fn login() -> ProviderEntry {
    ProviderEntry::anthropic_api("oauth://anthropic#a").with_auth(Auth::Bearer)
}

fn forwarded() -> ProviderEntry {
    ProviderEntry::anthropic_api("forwarded").with_auth(Auth::Bearer)
}

fn gateway() -> ProviderEntry {
    ProviderEntry::openai_compat("https://gateway.example/v1", KEY_REF)
}

/// A config naming the key entry `p1`, which never changes, and `varied`,
/// each behind a model of its own.
fn config(varied: Option<(&str, ProviderEntry)>) -> Config {
    let mut config = Config::default();
    for (name, entry) in std::iter::once(("p1", key())).chain(varied) {
        config
            .models
            .insert(format!("m-{name}"), ModelEntry::new(name, "u"));
        config.providers.insert(name.to_string(), entry);
    }
    config
}

/// A label says which credential served the requests, so it is read from
/// what was recorded with them. Only the entry a group is reported under
/// follows the config.
#[tokio::test]
async fn a_recorded_request_keeps_its_seat_label_whatever_its_provider_becomes() {
    // Arrange: (name, config, the entry `#p0` is reported under).
    let ledger = ledger_of_a_switched_provider().await;
    let mut unrouted = config(Some(("p0", key())));
    unrouted.models.remove("m-p0");
    let configs = [
        ("API key", config(Some(("p0", key()))), Some("p0")),
        ("switched to a login", config(Some(("p0", login()))), None),
        (
            "switched to the client's credential",
            config(Some(("p0", forwarded()))),
            None,
        ),
        ("renamed", config(Some(("renamed", key()))), None),
        ("removed", config(None), None),
        ("no model routes to it", unrouted, None),
        (
            "name reused by a gateway",
            config(Some(("p0", gateway()))),
            Some("p0"),
        ),
    ];
    let expected: BTreeMap<String, Figures> = [
        ("#p0", (1, 2)),
        ("#p1", (1, 16)),
        ("(client-provided)", (1, 4)),
        // The aged request and the two abandoned in flight.
        ("(unattributed)", (3, 8)),
        ("anthropic#a", (1, 1)),
    ]
    .map(|(label, figures)| (label.to_string(), figures))
    .into();

    for (name, config, entry) in configs {
        // Act
        let json = endpoint(&ledger.path, &config, GroupDim::Seat).await;
        let cli = cli(&ledger.path, &config, GroupDim::Seat);

        // Assert
        let groups: BTreeMap<&str, &Value> = json["data"]["groups"]
            .as_array()
            .expect("groups")
            .iter()
            .map(|group| (group["label"].as_str().expect("label"), group))
            .collect();
        let wire: BTreeMap<String, Figures> = groups
            .iter()
            .map(|(label, group)| {
                let count = |field: &str| group["metrics"][field].as_i64().expect("a count");
                (
                    (*label).to_string(),
                    (count("requests"), count("input_tokens")),
                )
            })
            .collect();
        assert_eq!(wire, expected, "{name}: endpoint");
        let shown: BTreeMap<String, Figures> = cli
            .iter()
            .map(|(label, m)| (label.clone(), (m.requests, m.input_tokens)))
            .collect();
        assert_eq!(shown, expected, "{name}: CLI");
        for (label, m) in &cli {
            assert_eq!(
                m.latency_p99_ms, m.latency_max_ms,
                "{name}: {label} has percentiles"
            );
        }
        assert_eq!(groups["#p0"]["account"], "#p0", "{name}");
        assert_eq!(
            groups["#p0"]["provider_entry"],
            Value::from(entry),
            "{name}"
        );
    }
}

/// The Accounts view finds an account's requests by this label, so the usage
/// crate must spell it the way the router names the account.
#[test]
fn a_configured_credentials_label_is_the_account_of_its_entry() {
    // Arrange
    let cloud = ProviderEntry::cloud_aws(
        Format::BedrockInvoke,
        "us-east-1",
        "aws://chain",
        Auth::AwsSigv4,
    );
    let config = Config {
        providers: [("keyed".to_string(), key()), ("cloud".to_string(), cloud)].into(),
        ..Config::default()
    };
    let (spec, _) = spec_from_body(
        br#"{"window":"all","group_by":"seat"}"#,
        &LocalZone::utc(),
        OffsetDateTime::now_utc(),
    )
    .expect("a valid body");

    for entry in ["keyed", "cloud"] {
        // Act
        let label = spec.group_label(&GroupKey {
            provider: Some(entry.to_string()),
            source: Some(CredentialSource::ConfiguredCredential),
            ..GroupKey::default()
        });

        // Assert
        let account = AccountIdentities::account_of_entry(&config, entry);
        assert_eq!(Some(label), account, "{entry}");
    }
}

const MILLION: i64 = 1_000_000;

/// The table price of every seeded upstream: `usd` per million input tokens
/// from the first-party vendor, five times that from each listed gateway, and
/// nothing for output.
fn write_prices(ledger: &Path, usd: f64) {
    let models =
        |usd: f64| ["up0", "up1", "a"].map(|id| json!({"id": id, "input": usd, "output": 0.0}));
    let table = json!({
        "schema_version": 1,
        "generated_at": "2026-11-01",
        "providers": [
            {"id": "anthropic", "models": models(usd)},
            {"id": "gateway", "api_host": "https://gateway.example/v1", "models": models(usd * 5.0)},
        ],
    });
    std::fs::write(ledger.with_file_name("prices.json"), table.to_string()).expect("write prices");
}

/// [`ledger_of_a_switched_provider`] with each input token made a million, so
/// at a dollar per million a request's dollars are its power of two.
async fn ledger_in_dollars() -> Ledger {
    let ledger = ledger_of_a_switched_provider().await;
    open(&ledger.path)
        .expect("open ledger")
        .conn()
        .execute(
            "UPDATE requests SET input_tokens = input_tokens * ?1",
            [MILLION],
        )
        .expect("scale the ledger");
    write_prices(&ledger.path, 1.0);
    ledger
}

/// Every column a cost read could depend on, of every row.
fn recorded(ledger: &Path) -> Vec<String> {
    let db = open(ledger).expect("open ledger");
    let mut stmt = db
        .conn()
        .prepare(
            "SELECT json_array(request_id, provider, provider_kind, seat, operation, \
             attempt_count, input_tokens, output_tokens, extra) FROM requests ORDER BY rowid",
        )
        .expect("prepare");
    stmt.query_map([], |row| row.get(0))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("rows")
}

/// A same-kind entry on `host`.
fn endpoint_of_the_same_kind(host: &str) -> ProviderEntry {
    key().with_base_url(format!("https://{host}/v1"))
}

/// Every metric set of an answer, each with its name.
fn metric_sets(json: &Value) -> Vec<(String, &Value)> {
    let data = &json["data"];
    let groups = data["groups"].as_array().expect("groups").iter();
    let buckets = data["series"]["buckets"]
        .as_array()
        .expect("buckets")
        .iter();
    std::iter::once(("totals".to_string(), &data["totals"]))
        .chain(groups.map(|g| (format!("group {}", g["label"]), &g["metrics"])))
        .chain(buckets.map(|b| (format!("bucket {}", b["start_ms"]), &b["metrics"])))
        .collect()
}

/// Assert that `cost_usd` is the configured credential's estimate and
/// `equivalent_cost_usd` the managed logins', on every metric set.
fn assert_each_cost_field_is_its_own_sources_estimate(json: &Value, at: &str) {
    for (set, m) in metric_sets(json) {
        for (field, source) in [
            ("cost_usd", "configured_credential"),
            ("equivalent_cost_usd", "managed_login"),
        ] {
            let estimate = &m["credential_sources"][source]["estimated_cost_usd"];
            assert_eq!(&m[field], estimate, "{at}: {field} of {set}: {m}");
        }
    }
}

/// The dollars of the login, the two key requests, the client's request and
/// the aged one.
type SourceDollars = [f64; 4];

const DOLLARS: SourceDollars = [1.0, 2.0 + 16.0, 4.0, 8.0];

fn sources_json([login, configured, client, unknown]: SourceDollars) -> Value {
    let entry = |requests: i64, usd: f64| json!({"requests": requests, "estimated_cost_usd": usd});
    json!({
        "managed_login": entry(1, login),
        "configured_credential": entry(2, configured),
        "client_provided": entry(1, client),
        "unknown": entry(1, unknown),
    })
}

fn cost_text([login, configured, client, unknown]: SourceDollars) -> String {
    format!("${configured:.2} (+sub ~${login:.2}, +client ~${client:.2}, +unknown ~${unknown:.2})")
}

/// Assert what both surfaces report for the whole ledger under `config`, by
/// every grouping.
async fn assert_reports(ledger: &Path, config: &Config, expected: SourceDollars, name: &str) {
    for dim in GroupDim::ALL {
        let at = format!("{name}, by {}", dim.as_str());

        // Act
        let json = endpoint(ledger, config, dim).await;
        let report = cli_report(ledger, config, dim);

        // Assert
        let totals = &json["data"]["totals"];
        assert_eq!(totals["credential_sources"], sources_json(expected), "{at}");
        assert_eq!(totals["cost_usd"], expected[1], "{at}");
        assert_eq!(totals["cost_status"], "partial", "{at}");
        assert_eq!(totals["equivalent_cost_usd"], expected[0], "{at}");
        assert_eq!(totals["equivalent_status"], "complete", "{at}");
        assert_eq!(totals["missing_prices"], json!([]), "{at}");
        assert_each_cost_field_is_its_own_sources_estimate(&json, &at);
        let wire: Vec<&Value> = json["data"]["groups"]
            .as_array()
            .expect("groups")
            .iter()
            .map(|group| &group["metrics"])
            .collect();
        let cli = |m: &QueryMetrics| serde_json::to_value(m).expect("metrics serialize");
        let comparable = |m: &Value| {
            let fields = ["requests", "cost_usd", "cost_status", "equivalent_cost_usd"];
            let more = ["equivalent_status", "credential_sources"];
            fields
                .into_iter()
                .chain(more)
                .map(|f| m[f].clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            comparable(&cli(&report.total.metrics)),
            comparable(totals),
            "{at}: CLI total"
        );
        assert_eq!(report.groups.len(), wire.len(), "{at}");
        for (row, group) in report.groups.iter().zip(wire) {
            assert_eq!(
                comparable(&cli(&row.metrics)),
                comparable(group),
                "{at}: {}",
                row.label
            );
        }
        let out = render_report(&report, &LocalZone::utc());
        let total = out
            .lines()
            .find(|line| line.starts_with("total"))
            .expect("a total line");
        assert!(
            total.contains(&format!("  {}  ", cost_text(expected))),
            "{at}: {total}"
        );
    }
}

/// What a request cost, and in which field, follows the credential recorded
/// with it. Only a config that names another endpoint of the same kind can
/// change an amount, because the endpoint is not recorded; it still moves no
/// request between sources.
#[tokio::test]
async fn no_config_change_moves_a_recorded_request_between_cost_fields() {
    // Arrange
    let ledger = ledger_in_dollars().await;
    let before = recorded(&ledger.path);
    let unlisted = ProviderEntry::openai_compat("https://unlisted.example/v1", KEY_REF);
    let steps = [
        ("API key", Some(("p0", key())), DOLLARS),
        ("switched to a login", Some(("p0", login())), DOLLARS),
        (
            "switched to the client's credential",
            Some(("p0", forwarded())),
            DOLLARS,
        ),
        ("key renamed", Some(("renamed", key())), DOLLARS),
        ("login renamed", Some(("renamed", login())), DOLLARS),
        ("removed", None, DOLLARS),
        (
            "name reused by a listed gateway of another kind",
            Some(("p0", gateway())),
            DOLLARS,
        ),
        (
            "name reused by an unlisted gateway of another kind",
            Some(("p0", unlisted)),
            DOLLARS,
        ),
        (
            "name reused by an unlisted endpoint of the same kind",
            Some(("p0", endpoint_of_the_same_kind("unlisted.example"))),
            DOLLARS,
        ),
        (
            "name reused by a listed endpoint of the same kind",
            Some(("p0", endpoint_of_the_same_kind("gateway.example"))),
            // Five times the price for every request of `p0`; the 16 of `p1`
            // stay.
            [5.0, 10.0 + 16.0, 20.0, 40.0],
        ),
    ];

    for (name, varied, expected) in steps {
        assert_reports(&ledger.path, &config(varied), expected, name).await;
    }
    assert_eq!(recorded(&ledger.path), before, "no read rewrote a row");
}

#[tokio::test]
async fn a_changed_rate_changes_each_sources_amount_and_moves_no_request() {
    let ledger = ledger_in_dollars().await;
    let config = config(Some(("p0", login())));
    assert_reports(&ledger.path, &config, DOLLARS, "at a dollar").await;

    write_prices(&ledger.path, 2.0);

    let doubled = DOLLARS.map(|usd| usd * 2.0);
    assert_reports(&ledger.path, &config, doubled, "at two dollars").await;
}

/// `cost_status` describes `cost_usd` alone, so a set of client-provided or
/// unknown requests reads `unpriced` and still has its estimate.
#[tokio::test]
async fn each_seat_group_reads_the_cost_fields_of_its_own_source() {
    // Arrange: (label, cost_usd, cost_status, equivalent_cost_usd,
    // equivalent_status, the group's one source and its dollars).
    let ledger = ledger_in_dollars().await;
    let expected = [
        (
            "#p0",
            json!(2.0),
            "priced",
            json!(null),
            "none",
            "configured_credential",
            2.0,
        ),
        (
            "#p1",
            json!(16.0),
            "priced",
            json!(null),
            "none",
            "configured_credential",
            16.0,
        ),
        (
            "(client-provided)",
            json!(null),
            "unpriced",
            json!(null),
            "none",
            "client_provided",
            4.0,
        ),
        (
            "(unattributed)",
            json!(null),
            "unpriced",
            json!(null),
            "none",
            "unknown",
            8.0,
        ),
        (
            "anthropic#a",
            json!(null),
            "subscription",
            json!(1.0),
            "complete",
            "managed_login",
            1.0,
        ),
    ];

    for (name, entry) in [("key", key()), ("login", login()), ("client", forwarded())] {
        // Act
        let json = endpoint(&ledger.path, &config(Some(("p0", entry))), GroupDim::Seat).await;

        // Assert
        let groups = json["data"]["groups"].as_array().expect("groups");
        assert_eq!(groups.len(), expected.len(), "{name}: {json}");
        for (group, want) in groups.iter().zip(&expected) {
            let (label, cost, status, equivalent, equivalent_status, source, usd) = want;
            let m = &group["metrics"];
            assert_eq!(group["label"], *label, "{name}");
            assert_eq!(&m["cost_usd"], cost, "{name}: {label}");
            assert_eq!(m["cost_status"], *status, "{name}: {label}");
            assert_eq!(&m["equivalent_cost_usd"], equivalent, "{name}: {label}");
            assert_eq!(
                m["equivalent_status"], *equivalent_status,
                "{name}: {label}"
            );
            assert_eq!(
                m["credential_sources"],
                json!({*source: {"requests": 1, "estimated_cost_usd": usd}}),
                "{name}: {label}"
            );
        }
    }
}

/// A request refused before any attempt, with or without a provider, adds no
/// dollars, no `$0` and no gap, so it never makes a priced set `partial`.
#[tokio::test]
async fn a_request_with_no_attempt_and_no_usage_leaves_every_cost_field_alone() {
    // Arrange: one alias per row. The served row is the control: two dollars.
    let dir = tempfile::tempdir().expect("tempdir");
    let ledger = dir.path().join("usage.db");
    let now_ms = crate::local_time::unix_ms(OffsetDateTime::now_utc());
    let db = open(&ledger).expect("open ledger");
    for (alias, provider, attempts, input) in [
        ("refused", Some("p0"), 0, None),
        ("served", Some("p0"), 1, Some(2 * MILLION)),
        ("undispatched", None, 0, None),
    ] {
        db.conn()
            .execute(
                "INSERT INTO requests (ts_start, ts_end, request_id, ingress_dialect, \
                 requested_model, alias, model, provider, upstream, provider_kind, stream, \
                 outcome, latency_ms, tool_count, msg_count, attempt_count, fallback_count, \
                 input_tokens, operation) \
                 VALUES (?1, ?1, ?2, 'anthropic', 'm', ?2, 'm', ?3, 'up0', 'anthropic-api', 0, \
                 'gate_blocked', 1, 0, 0, ?4, 0, ?5, 'inference')",
                rusqlite::params![now_ms, alias, provider, attempts, input],
            )
            .expect("insert row");
    }
    drop(db);
    write_prices(&ledger, 1.0);
    let served = json!({"requests": 1, "estimated_cost_usd": 2.0});

    for (name, entry) in [("key", key()), ("login", login())] {
        let config = config(Some(("p0", entry)));

        // Act
        let json = endpoint(&ledger, &config, GroupDim::Alias).await;
        let report = cli_report(&ledger, &config, GroupDim::Alias);

        // Assert
        let sets = metric_sets(&json);
        let set = |wanted: &str| sets.iter().find(|(set, _)| set == wanted).expect(wanted).1;
        for unused in ["group \"refused\"", "group \"undispatched\""] {
            let m = set(unused);
            assert_eq!(m["requests"], 1, "{name}: {unused}");
            assert_eq!(m["cost_usd"], json!(null), "{name}: {unused}");
            assert_eq!(m["cost_status"], "unpriced", "{name}: {unused}");
            assert_eq!(m["equivalent_cost_usd"], json!(null), "{name}: {unused}");
            assert_eq!(m["equivalent_status"], "none", "{name}: {unused}");
            assert_eq!(m["credential_sources"], json!({}), "{name}: {unused}");
            assert_eq!(m["missing_prices"], json!([]), "{name}: {unused}");
        }
        for priced in ["group \"served\"", "totals"] {
            let m = set(priced);
            assert_eq!(m["cost_usd"], 2.0, "{name}: {priced}");
            assert_eq!(m["cost_status"], "priced", "{name}: {priced}");
            assert_eq!(m["equivalent_status"], "none", "{name}: {priced}");
            assert_eq!(
                m["credential_sources"],
                json!({"configured_credential": served}),
                "{name}"
            );
            assert_eq!(m["missing_prices"], json!([]), "{name}: {priced}");
        }
        assert_eq!(set("totals")["requests"], 3, "{name}");
        let out = render_report(&report, &LocalZone::utc());
        let line = |label: &str| {
            out.lines()
                .find(|line| line.starts_with(label))
                .unwrap_or_else(|| panic!("no {label} line in\n{out}"))
        };
        assert!(line("total").contains("  $2.00  "), "{name}: {out}");
        for unused in ["refused", "undispatched"] {
            assert!(line(unused).contains("  n/a  "), "{name}: {out}");
        }
        assert!(!line("total").contains("partial"), "{name}: {out}");
    }
}

include!("query_exact_evidence_tests.rs");
