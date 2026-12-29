// Rows whose credential source only their own attempt count and marker can
// tell, each beside an ordinary row that differs in that one fact: no other
// column may stand in for either.
// `include!`d into `query_payment_category_tests.rs`, so the imports and
// helpers there stay in scope. Do not add `use` lines here.

/// One success. Each reports a different power of two million input tokens, or
/// no usage, at a dollar per million, so every sum names its rows.
struct Recorded {
    /// Also the row's alias, so the alias grouping reports it alone.
    name: &'static str,
    model: &'static str,
    provider: &'static str,
    kind: &'static str,
    seat: Option<&'static str>,
    marked: bool,
    attempts: i64,
    millions: Option<i64>,
    source: Option<&'static str>,
    seat_group: &'static str,
    /// The stored client, `None` on a row from before it was recorded.
    client: Option<&'static str>,
}

const KEYED: Recorded = Recorded {
    name: "key",
    model: "m-one",
    provider: "one",
    kind: "anthropic-api",
    seat: None,
    marked: false,
    attempts: 1,
    millions: Some(1),
    source: Some("configured_credential"),
    seat_group: "#one",
    client: None,
};

const NO_ATTEMPT: Recorded = Recorded {
    attempts: 0,
    source: Some("unknown"),
    seat_group: "(unattributed)",
    ..KEYED
};

const ZERO_ATTEMPTS: [Recorded; 9] = [
    KEYED,
    Recorded {
        name: "key, 0 attempts",
        millions: Some(2),
        ..NO_ATTEMPT
    },
    Recorded {
        name: "key, 0 attempts, no usage",
        millions: None,
        source: None,
        ..NO_ATTEMPT
    },
    Recorded {
        name: "login",
        client: Some("codex_cli"),
        seat: Some("anthropic#work"),
        millions: Some(4),
        source: Some("managed_login"),
        seat_group: "anthropic#work",
        ..KEYED
    },
    Recorded {
        name: "login, 0 attempts",
        client: Some("other"),
        seat: Some("anthropic#work"),
        millions: Some(8),
        seat_group: "anthropic#work",
        ..NO_ATTEMPT
    },
    Recorded {
        name: "login, 0 attempts, no usage",
        seat: Some("anthropic#work"),
        millions: None,
        source: None,
        seat_group: "anthropic#work",
        ..NO_ATTEMPT
    },
    Recorded {
        name: "client",
        client: Some("claude_code"),
        marked: true,
        millions: Some(16),
        source: Some("client_provided"),
        seat_group: "(client-provided)",
        ..KEYED
    },
    Recorded {
        name: "client, 0 attempts",
        marked: true,
        millions: Some(32),
        ..NO_ATTEMPT
    },
    Recorded {
        name: "client, 0 attempts, no usage",
        marked: true,
        millions: None,
        source: None,
        ..NO_ATTEMPT
    },
];

const MARKED_GATEWAY: [Recorded; 2] = [
    Recorded {
        name: "gateway key",
        model: "m-gateway",
        provider: "gateway",
        kind: "openai-compat",
        millions: Some(64),
        seat_group: "#gateway",
        ..KEYED
    },
    Recorded {
        name: "gateway client",
        client: Some("claude_code"),
        model: "m-gateway",
        provider: "gateway",
        kind: "openai-compat",
        marked: true,
        millions: Some(128),
        source: Some("client_provided"),
        seat_group: "(client-provided)",
        ..KEYED
    },
];

fn recorded_ledger(path: &Path, rows: &[Recorded]) {
    let db = open(path).expect("open ledger");
    let now = crate::local_time::unix_ms(OffsetDateTime::now_utc());
    for row in rows {
        db.conn()
            .execute(
                "INSERT INTO requests (ts_start, ts_end, request_id, ingress_dialect, \
                 requested_model, alias, model, provider, provider_kind, upstream, seat, \
                 stream, outcome, latency_ms, tool_count, msg_count, attempt_count, \
                 fallback_count, operation, extra, input_tokens, harness) \
                 VALUES (?1, ?1, ?2, 'anthropic', ?3, ?2, ?3, ?4, ?5, 'up', ?6, 0, 'ok', 10, \
                 0, 1, ?7, 0, 'inference', ?8, ?9, ?10)",
                rusqlite::params![
                    now - 1_000,
                    row.name,
                    row.model,
                    row.provider,
                    row.kind,
                    row.seat,
                    row.attempts,
                    row.marked.then_some(r#"{"credential_source":"forwarded"}"#),
                    row.millions.map(|n| n * MILLION),
                    row.client,
                ],
            )
            .expect("insert row");
    }
}

fn dollar_config() -> Config {
    let mut config = Config::default();
    for (provider, entry) in [
        ("one", key()),
        (
            "gateway",
            ProviderEntry::openai_compat("https://gateway.example/v1", KEY_REF),
        ),
    ] {
        config.providers.insert(provider.to_string(), entry);
        let mut model = ModelEntry::new(provider, "up");
        model.pricing = Some(routectl_router::PricingConfig {
            input_per_mtok: Some(1.0),
            ..Default::default()
        });
        config.models.insert(format!("m-{provider}"), model);
    }
    config
}

/// What one metric set reports: its requests, its input tokens, its
/// `cost_usd`, and each source's requests and dollars.
type Reported = (i64, i64, Option<f64>, BTreeMap<String, (i64, f64)>);

fn expected_of<'a>(rows: impl Iterator<Item = &'a Recorded>) -> Reported {
    let mut out = Reported::default();
    for row in rows {
        let millions = row.millions.unwrap_or_default();
        out.0 += 1;
        out.1 += millions * MILLION;
        if let Some(source) = row.source {
            let entry = out.3.entry(source.to_string()).or_default();
            entry.0 += 1;
            entry.1 += millions as f64;
        }
    }
    out.2 = out.3.get("configured_credential").map(|(_, usd)| *usd);
    out
}

fn reported(metrics: &Value) -> Reported {
    let sources = metrics["credential_sources"].as_object().expect("a map");
    (
        metrics["requests"].as_i64().expect("requests"),
        metrics["input_tokens"].as_i64().expect("input tokens"),
        match metrics.get("cost_usd").expect("a cost field") {
            Value::Null => None,
            usd => Some(usd.as_f64().expect("an amount or null")),
        },
        sources
            .iter()
            .map(|(source, entry)| {
                let requests = entry["requests"].as_i64().expect("a count");
                let usd = entry["estimated_cost_usd"].as_f64().expect("an amount");
                (source.clone(), (requests, usd))
            })
            .collect(),
    )
}

/// Assert every group and the totals of `rows` through both surfaces, and that
/// the CLI prints `total_cost` for the window.
async fn assert_reported_exactly(rows: &[Recorded], total_cost: &str) {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("usage.db");
    recorded_ledger(&path, rows);
    let config = dollar_config();
    let totals = expected_of(rows.iter());
    let combined: f64 = totals.3.values().map(|(_, usd)| usd).sum();
    let seeded: i64 = rows.iter().filter_map(|row| row.millions).sum();
    assert_eq!(combined, seeded as f64, "every priced dollar has a source");

    for dim in GroupDim::ALL {
        let label = |row: &Recorded| match dim {
            GroupDim::Model => row.model,
            GroupDim::Alias => row.name,
            GroupDim::Provider => row.provider,
            GroupDim::Seat => row.seat_group,
            GroupDim::Client => row.client.unwrap_or("other"),
        };
        let labels: std::collections::BTreeSet<&str> = rows.iter().map(label).collect();
        let groups: BTreeMap<String, Reported> = labels
            .into_iter()
            .map(|name| {
                let members = rows.iter().filter(|row| label(row) == name);
                (name.to_string(), expected_of(members))
            })
            .collect();

        // Act
        let json = endpoint(&path, &config, dim).await;
        let report = cli_report(&path, &config, dim);

        // Assert
        let at = dim.as_str();
        let served: BTreeMap<String, Reported> = json["data"]["groups"]
            .as_array()
            .expect("groups")
            .iter()
            .map(|group| {
                let label = group["label"].as_str().expect("label").to_string();
                (label, reported(&group["metrics"]))
            })
            .collect();
        assert_eq!(served, groups, "endpoint by {at}");
        assert_eq!(
            reported(&json["data"]["totals"]),
            totals,
            "endpoint total by {at}"
        );

        let printed = render_report(&report, &LocalZone::utc());
        let value = |metrics: &QueryMetrics| serde_json::to_value(metrics).expect("metrics");
        let total = reported(&value(&report.total.metrics));
        let listed: BTreeMap<String, Reported> = report
            .groups
            .into_iter()
            .map(|row| (row.label, reported(&value(&row.metrics))))
            .collect();
        assert_eq!(listed, groups, "CLI by {at}");
        assert_eq!(total, totals, "CLI total by {at}");
        let line = printed
            .lines()
            .find(|line| line.starts_with("total"))
            .expect("a total");
        assert!(line.contains(total_cost), "CLI by {at}: {line}");
    }
}

#[tokio::test]
async fn a_success_with_no_attempt_has_no_credential_and_keeps_its_dollars_unknown() {
    assert_reported_exactly(
        &ZERO_ATTEMPTS,
        "$1.00 (+sub ~$4.00, +client ~$16.00, +unknown ~$42.00)",
    )
    .await;
}

#[tokio::test]
async fn the_client_marker_counts_whatever_the_provider_kind() {
    assert_reported_exactly(&MARKED_GATEWAY, "$64.00 (+client ~$128.00)").await;
}
