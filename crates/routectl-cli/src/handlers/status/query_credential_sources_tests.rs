// `credential_sources` on the `/status/query` body, from ledger rows of every
// source under one provider name, through the route and its own pricer.
// `include!`d into `query_tests.rs`, so the helpers there stay in scope. All
// imports come from the host -- do not add `use` lines here.

const SOURCED_PROVIDER: &str = "shared";
const SOURCED_MODEL: &str = "sourced-model";

/// `(source, seat, operation, extra, dollars of input per request)`.
type Sourced = (
    &'static str,
    Option<&'static str>,
    Option<&'static str>,
    Option<&'static str>,
    i64,
);

const SOURCED: [Sourced; 4] = [
    (
        "managed_login",
        Some("anthropic#work"),
        Some("inference"),
        None,
        1,
    ),
    ("configured_credential", None, Some("inference"), None, 2),
    (
        "client_provided",
        None,
        Some("inference"),
        Some(r#"{"credential_source":"forwarded"}"#),
        4,
    ),
    ("unknown", None, None, None, 8),
];

/// One provider entry under `credential`, its model priced at a dollar per
/// million input tokens and a dollar per million 5-minute cache writes.
fn sourced_router(credential: &str) -> Router {
    let mut config = Config::default();
    config.providers.insert(
        SOURCED_PROVIDER.to_string(),
        ProviderEntry::anthropic_api(credential),
    );
    let mut entry = ModelEntry::new(SOURCED_PROVIDER, "up-sourced");
    entry.pricing = Some(PricingConfig {
        input_per_mtok: Some(1.0),
        cache_write_5m_per_mtok: Some(1.0),
        ..Default::default()
    });
    config.models.insert(SOURCED_MODEL.to_string(), entry);
    Router::new(Arc::new(config))
}

/// How many days apart the rows of each source are seeded, ending now: a span
/// long enough that the read runs in parallel slices.
const SOURCED_DAYS: [i64; 4] = [0, 5, 12, 19];

/// Seed one request per source and day, and one never attempted. With
/// `bad_split`, the client's latest request reports more cache writes per
/// lifetime than in total.
fn seed_sourced_ledger(path: &Path, bad_split: bool) {
    let db = open(path).expect("open ledger");
    let now = crate::local_time::unix_ms(time::OffsetDateTime::now_utc());
    let insert = |id: String, ts: i64, row: &Sourced, attempts: i64, writes: Option<&str>| {
        let (_, seat, operation, extra, usd) = *row;
        db.conn()
            .execute(
                "INSERT INTO requests (ts_start, ts_end, request_id, ingress_dialect, \
                 requested_model, alias, model, provider, upstream, provider_kind, \
                 stream, outcome, latency_ms, tool_count, msg_count, attempt_count, \
                 fallback_count, seat, operation, extra, input_tokens, \
                 cache_write_tokens, cache_write_lifetimes) \
                 VALUES (?1, ?1, ?2, 'anthropic', ?3, 'al', ?3, ?4, 'up-sourced', \
                 'anthropic-api', 0, 'ok', 10, 0, 0, ?5, 0, ?6, ?7, ?8, ?9, ?10, ?11)",
                rusqlite::params![
                    ts,
                    id,
                    SOURCED_MODEL,
                    SOURCED_PROVIDER,
                    attempts,
                    seat,
                    operation,
                    extra,
                    (attempts > 0).then_some(usd * 1_000_000),
                    writes.map(|_| 10),
                    writes,
                ],
            )
            .expect("seed row");
    };
    for days in SOURCED_DAYS {
        for row in &SOURCED {
            let bad = bad_split && days == 0 && row.0 == "client_provided";
            insert(
                format!("{}-{days}", row.0),
                now - days * 86_400_000,
                row,
                1,
                bad.then_some(r#"{"300":20}"#),
            );
        }
    }
    insert("never-attempted".to_string(), now, &SOURCED[1], 0, None);
}

/// The entries of every metric set in `sets` added up, as the body would
/// carry them.
fn summed_sources(sets: &[&Value]) -> Value {
    let mut sums: std::collections::BTreeMap<String, (i64, f64)> = Default::default();
    for set in sets {
        for (source, entry) in set["credential_sources"].as_object().expect("a map") {
            let sum = sums.entry(source.clone()).or_default();
            sum.0 += entry["requests"].as_i64().expect("a count");
            sum.1 += entry["estimated_cost_usd"].as_f64().expect("an amount");
        }
    }
    sums.into_iter()
        .map(|(source, (requests, usd))| (source, source_entry(requests, Some(usd))))
        .collect::<serde_json::Map<_, _>>()
        .into()
}

/// Assert that each cost field is its own source's estimate, null with no
/// entry, on every set.
fn assert_cost_fields_match_sources(sets: &[&Value], at: &str) {
    for set in sets {
        let estimate = |source: &str| &set["credential_sources"][source]["estimated_cost_usd"];
        assert_eq!(&set["cost_usd"], estimate("configured_credential"), "{at}");
        assert_eq!(
            &set["equivalent_cost_usd"],
            estimate("managed_login"),
            "{at}"
        );
    }
}

fn source_entry(requests: i64, usd: Option<f64>) -> Value {
    serde_json::json!({"requests": requests, "estimated_cost_usd": usd})
}

#[tokio::test]
async fn one_provider_name_reports_each_sources_dollars_on_every_metric_set() {
    // Arrange: the same rows are read under each credential the provider could
    // hold now.
    let expected = serde_json::json!({
        "managed_login": source_entry(4, Some(4.0)),
        "configured_credential": source_entry(4, Some(8.0)),
        "client_provided": source_entry(4, Some(16.0)),
        "unknown": source_entry(4, Some(32.0)),
    });
    for credential in ["env://ROUTECTL_QUERY_KEY_TEST", "oauth://anthropic#work"] {
        for group_by in ["provider", "model", "alias", "seat"] {
            let dir = TempDir::new().unwrap();
            let path = dir.path().join("usage.db");
            seed_sourced_ledger(&path, false);
            let state = state_over_router(path, sourced_router(credential));
            let body = format!(r#"{{"window":"all","group_by":"{group_by}","bucket":"day"}}"#);

            // Act
            let (status, json) = send(state, QUERY_METHOD, &body).await;

            // Assert
            assert_eq!(status, StatusCode::OK);
            assert_eq!(json["schema_version"], 10, "{json}");
            let data = &json["data"];
            let at = format!("{credential} by {group_by}: {json}");
            assert_eq!(data["totals"]["cost_usd"], 8.0, "{at}");
            assert_eq!(data["totals"]["equivalent_cost_usd"], 4.0, "{at}");
            assert_eq!(data["totals"]["requests"], 17, "{at}");
            assert_eq!(data["totals"]["credential_sources"], expected, "{at}");
            let groups = data["groups"].as_array().expect("groups");
            let sets: Vec<&Value> = groups.iter().map(|group| &group["metrics"]).collect();
            assert_eq!(summed_sources(&sets), expected, "{at}");
            assert_cost_fields_match_sources(&sets, &at);
            assert_cost_fields_match_sources(&[&data["totals"]], &at);
            let buckets = data["series"]["buckets"].as_array().expect("buckets");
            let sets: Vec<&Value> = buckets.iter().map(|bucket| &bucket["metrics"]).collect();
            assert_eq!(summed_sources(&sets), expected, "{at}");
            assert_cost_fields_match_sources(&sets, &at);
            let idle = sets
                .iter()
                .find(|set| set["requests"] == 0)
                .expect("a day with no request");
            assert_eq!(idle["credential_sources"], serde_json::json!({}), "{at}");
        }
    }
}

#[tokio::test]
async fn a_bad_lifetime_split_withholds_only_its_own_sources_dollars() {
    // Arrange
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("usage.db");
    seed_sourced_ledger(&path, true);
    let state = state_over_router(path, sourced_router("env://ROUTECTL_QUERY_KEY_TEST"));

    // Act
    let body = r#"{"window":"all","group_by":"provider"}"#;
    let (_, json) = send(state, QUERY_METHOD, body).await;

    // Assert
    let expected = serde_json::json!({
        "managed_login": source_entry(4, Some(4.0)),
        "configured_credential": source_entry(4, Some(8.0)),
        "client_provided": source_entry(4, None),
        "unknown": source_entry(4, Some(32.0)),
    });
    for metrics in [
        &json["data"]["groups"][0]["metrics"],
        &json["data"]["totals"],
    ] {
        assert_eq!(metrics["credential_sources"], expected, "{json}");
        assert_eq!(metrics["cost_usd"], 8.0, "{json}");
        assert_eq!(
            metrics["missing_price_dimensions"],
            serde_json::json!(["cache write (unknown lifetime)"]),
            "{json}"
        );
    }
}
