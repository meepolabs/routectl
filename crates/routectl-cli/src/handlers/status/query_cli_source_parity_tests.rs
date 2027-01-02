// The `--detail` cost cell against the endpoint's `credential_sources`, source
// by source. `include!`d into `query_cli_parity_tests.rs`, so the fixture and
// the imports there stay in scope -- do not add `use` lines here.

/// The text under `cost` on the row labelled `label`. Columns are separated
/// by at least two spaces, and a cell never holds two in a row.
fn cost_cell_text(out: &str, label: &str) -> String {
    let cells = |line: &str| -> Vec<String> {
        line.split("  ")
            .map(str::trim)
            .filter(|cell| !cell.is_empty())
            .map(str::to_string)
            .collect()
    };
    let mut rows = out.lines().skip(1).map(cells);
    let header = rows.next().expect("a header");
    let column = header
        .iter()
        .position(|h| h == "cost")
        .expect("a cost column");
    rows.find(|row| row[0] == label)
        .unwrap_or_else(|| panic!("rendered `{label}` row in\n{out}"))[column]
        .clone()
}

/// The sources a cost cell names, each with its printed amount. The cell has
/// no word for a configured credential, so that one is absent without an
/// amount.
fn printed_sources(cell: &str) -> Vec<(CredentialSource, Option<String>)> {
    let cell = cell.replace(" partial", "");
    let (head, others) = cell.split_once(" (").unwrap_or((&cell, ""));
    let mut printed = Vec::new();
    for part in others
        .trim_end_matches(')')
        .split(", ")
        .filter(|p| !p.is_empty())
    {
        let (word, amount) = match part.split_once(" ~$") {
            Some((word, amount)) => (word, Some(amount.to_string())),
            None => (part, None),
        };
        let source = match word.trim_start_matches('+') {
            "sub" | "subscription" => CredentialSource::ManagedLogin,
            "client" => CredentialSource::ClientProvided,
            "unknown" => CredentialSource::Unknown,
            other => panic!("unexpected source word {other:?} in {cell:?}"),
        };
        printed.push((source, amount));
    }
    if let Some(amount) = head.strip_prefix('$') {
        printed.push((
            CredentialSource::ConfiguredCredential,
            Some(amount.to_string()),
        ));
    }
    printed.sort();
    printed
}

/// The endpoint's entries of one metric set, as [`printed_sources`] reads
/// them off a cell.
fn endpoint_sources(m: &QueryMetrics) -> Vec<(CredentialSource, Option<String>)> {
    m.credential_sources
        .iter()
        .map(|(source, share)| (*source, share.estimated_cost_usd.map(dashboard_money)))
        .filter(|(source, amount)| {
            amount.is_some() || *source != CredentialSource::ConfiguredCredential
        })
        .collect()
}

/// Assert that every row of `cli` prints the amounts `endpoint` holds for it,
/// source by source, and return what was printed.
fn assert_sources_agree(
    cli: &WindowReport,
    endpoint: &QueryResult,
    case: &str,
) -> Vec<(CredentialSource, Option<String>)> {
    let out = render_report(cli, &zone());
    let sets = endpoint
        .groups
        .iter()
        .map(|g| (g.label.as_str(), &g.metrics))
        .chain([("total", &endpoint.totals)]);
    let mut all = Vec::new();
    for (label, metrics) in sets {
        let cell = cost_cell_text(&out, label);
        let printed = printed_sources(&cell);
        assert_eq!(printed, endpoint_sources(metrics), "{case} {label}: {cell}");
        assert_eq!(
            cell.contains("partial"),
            cell.contains('$') && !metrics.missing_prices.is_empty(),
            "{case} {label}: {cell}"
        );
        all.extend(printed);
    }
    all
}

#[test]
fn the_cli_prints_each_sources_amount_as_the_endpoint_reports_it() {
    // Arrange
    let fx = fixture();

    // Act + Assert
    let mut printed = Vec::new();
    for (by, dim) in groupings() {
        let cli = cli_report_with(&fx, "--all", by, true);
        let endpoint = endpoint_result(&fx, "all", dim);
        printed.extend(assert_sources_agree(&cli, &endpoint, dim));
    }

    // The control: the fixture yields a figure two decimals would change, and
    // a source with requests and no amount.
    assert!(
        printed
            .iter()
            .any(|(_, amount)| amount.as_deref().is_some_and(|a| a.starts_with("0."))),
        "{printed:?}"
    );
    assert!(
        printed.contains(&(CredentialSource::ClientProvided, None)),
        "{printed:?}"
    );
}

/// `(model, credential, input tokens)` of each row. Input is priced at a
/// dollar per million tokens, except on `unlisted`, which has no price.
const FOUR_SOURCES: [(&str, RowCredential<'static>, i64); 8] = [
    ("every", RowCredential::Key, 5_000_000),
    ("every", RowCredential::Login("work"), 12_340_000),
    ("every", RowCredential::Client, 4_000_000),
    ("every", RowCredential::Unrecorded, 8_000_000),
    ("keyed", RowCredential::Key, 5_000_000),
    ("no-key", RowCredential::Login("work"), 12_340_000),
    ("no-key", RowCredential::Client, 4_000_000),
    ("unlisted", RowCredential::Client, 1_000_000),
];

/// A served request of `model` that used `input` tokens and nothing else.
const fn source_shape(
    model: &'static str,
    credential: RowCredential<'static>,
    input: i64,
) -> Shape {
    Shape {
        model,
        alias: "al",
        provider: "shared",
        upstream: "up-shared",
        credential,
        stream: false,
        outcome: "ok",
        error_class: None,
        latency_ms: 1_000,
        ttfb_ms: None,
        input: Some(input),
        output: Some(0),
        cache_read: None,
        cache_write: None,
        lifetimes: None,
    }
}

/// [`FOUR_SOURCES`] under one provider name whose entry now holds
/// `credential`.
fn four_source_fixture(credential: &str) -> Fixture {
    let dir = TempDir::new().expect("tempdir");
    let ledger = dir.path().join("usage.db");
    let db = open(&ledger).expect("open ledger");
    for (i, (model, credential, input)) in FOUR_SOURCES.into_iter().enumerate() {
        let shape = source_shape(model, credential, input);
        insert(&db, &format!("s{i}"), instants()[0], &shape);
    }
    let mut config = Config::default();
    config.providers.insert(
        "shared".to_string(),
        ProviderEntry::anthropic_api(credential),
    );
    let rates = PricingConfig {
        input_per_mtok: Some(1.0),
        ..Default::default()
    };
    for model in ["every", "keyed", "no-key"] {
        add_model(
            &mut config,
            model,
            "shared",
            "up-shared",
            Some(rates.clone()),
        );
    }
    let book = Arc::new(PriceBook::new(dir.path().join("prices.json")));
    Fixture {
        _dir: dir,
        ledger,
        config,
        book,
    }
}

const FOUR_SOURCE_TABLE: &str = "\
== today ==
model     reqs  err  input  output  cache_read  hit%                                                            cost  ctx_peak  ctx_avg  cache_wr  ttft_p50  ttft_p90  ttft_p99  tok/s  srv_tools
every        4    0  29.3M       0           -     -           $5.00 (+sub ~$12.34, +client ~$4.00, +unknown ~$8.00)     12.3M     7.3M         -         -         -         -      -          -
keyed        1    0     5M       0           -     -                                                           $5.00        5M       5M         -         -         -         -      -          -
no-key       2    0  16.3M       0           -     -                                n/a (sub ~$12.34, client ~$4.00)     12.3M     8.2M         -         -         -         -      -          -
unlisted     1    0     1M       0           -     -                                                    n/a (client)        1M       1M         -         -         -         -      -          -
total        8    0  51.7M       0           -     -  $10.00 (+sub ~$24.68, +client ~$8.00, +unknown ~$8.00) partial     12.3M     6.5M         -         -         -         -      -          -
";

#[test]
fn a_four_source_ledger_prints_the_same_amounts_the_endpoint_reports_whatever_the_config_names_now()
{
    for credential in ["env://SHARED_KEY", "oauth://anthropic#work"] {
        // Arrange
        let fx = four_source_fixture(credential);

        // Act
        let cli = cli_report_with(&fx, "--today", None, true);
        let endpoint = endpoint_result(&fx, "today", "model");
        let out = render_report(&cli, &zone());
        let plain = render_report(&cli_report(&fx, "--today", None), &zone());

        // Assert
        let table: String = out.split_inclusive('\n').take(7).collect();
        assert_eq!(table, FOUR_SOURCE_TABLE, "{credential}:\n{table}");
        assert_sources_agree(&cli, &endpoint, credential);
        assert!(
            !plain.contains('$'),
            "cost is under --detail only:\n{plain}"
        );
    }
}
