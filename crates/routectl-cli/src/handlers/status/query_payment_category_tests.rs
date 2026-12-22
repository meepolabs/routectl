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
use serde_json::Value;
use tower::ServiceExt;

use super::*;
use crate::commands::pricing::PriceSnapshot;
use crate::commands::usage::{UsageArgs, build_window_reports};
use crate::handlers::ingress_handle::usage_row_evidence_tests::ledger_of_a_switched_provider;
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
    let body = format!(r#"{{"window":"all","group_by":"{}"}}"#, dim.as_str());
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

/// The groups of `routectl usage --all --detail`, by label.
fn cli(ledger: &Path, config: &Config, dim: GroupDim) -> BTreeMap<String, QueryMetrics> {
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
