//! `routectl config show --effective` -- the provenance-annotated effective
//! view.
//!
//! Plain `config show` dumps `config.toml` verbatim (secrets redacted).
//! `--effective` additionally renders the surfaces where more than one layer
//! competes for a value, tagging each with the layer that won:
//!
//!   - settings (every scalar key, `(file)` when `config.toml` sets it,
//!     `(default)` when the value is the one in code, `(from <path>)` when
//!     another entry's value applies),
//!   - model facts (context window, output fill and each price field, tagged
//!     with a fixed source token and, for a table price, the table date),
//!   - retry class policy (baked class default vs a `[retry.classes]` count,
//!     which for `timeout` includes an inherited `network-error` count),
//!   - resolved tuning (breaker, RPM and timeout cells, each tagged with the
//!     model, provider, pool, global or default tier that supplied it), and
//!   - capability cells (the config-derived override layer, tagged with the
//!     source that set it).
//!
//! The derivation lives router-side ([`routectl_router::derive_effective_view`])
//! and is pure over the config and the price tables; this module
//! is render-only.

use routectl_core::Result;
use std::fmt::Display;

use super::config_settings::redacted_settings_lines;
use crate::server::LoadedConfig;

use routectl_router::prices::{PriceSource, PriceTable};
use routectl_router::{
    BreakerThreshold, ClassPolicyCell, ClassPolicySource, ModelCell, OverrideRow, OverrideVerdict,
    PriceTableDates, Resolved, ResolvedTuning, TuningRow, TuningSource, TuningTargetKind,
    derive_effective_view,
};

/// Print the plain redacted config dump, then the provenance-annotated
/// effective view (settings + model facts + retry class policy +
/// resolved tuning + capability cells). Values and settings provenance
/// both come from `loaded`, the one read of the config file; `refreshed`
/// and `shipped` are the price tables the model prices resolve against.
pub fn show_effective(
    loaded: &LoadedConfig,
    refreshed: Option<&PriceTable>,
    shipped: Option<&PriceTable>,
) -> Result<()> {
    let config = &loaded.config;
    super::config::show(config)?;

    println!("effective view -- provenance-annotated");
    render_settings(loaded)?;
    let view = derive_effective_view(config, refreshed, shipped);
    render_model_facts(&view.models, &view.price_tables);
    render_class_cells(&view.classes);
    render_tuning_cells(&view.tuning);
    render_capability_cells(&view.capabilities);
    Ok(())
}

/// The settings block of `loaded`, from its own config and raw text.
fn settings_block(loaded: &LoadedConfig) -> Result<Vec<String>> {
    redacted_settings_lines(&loaded.config, &loaded.raw_text)
}

/// Render every scalar setting of the redacted config tagged with its
/// source.
fn render_settings(loaded: &LoadedConfig) -> Result<()> {
    let lines = settings_block(loaded)?;
    println!(
        "\nsettings (file: config.toml sets it; default: the value in code; from: \
         another entry's value applies; the five tiered keys an entry leaves unset \
         resolve under resolved tuning):"
    );
    for line in lines {
        println!("{line}");
    }
    Ok(())
}

/// Render the price-table dates, then one line per `[models.X]` entry with
/// its window, fill and price facts.
fn render_model_facts(cells: &[ModelCell], dates: &PriceTableDates) {
    println!(
        "\nmodel facts (prices: [models.X.pricing] > refreshed > shipped; \
         {}; fill: model-config or default, `routectl doctor` shows a learned ceiling \
         lowering it):",
        table_dates_text(dates)
    );
    if cells.is_empty() {
        println!("  (no [models] entries)");
        return;
    }
    for cell in cells {
        println!("{}", model_facts_line(cell, dates));
    }
}

/// `refreshed table <date|none>, shipped table <date|none>`.
fn table_dates_text(dates: &PriceTableDates) -> String {
    let date = |d: Option<routectl_router::prices::TableDate>| {
        d.map_or_else(|| "none".to_string(), |d| d.to_string())
    };
    format!(
        "refreshed table {}, shipped table {}",
        date(dates.refreshed),
        date(dates.shipped)
    )
}

/// Format one model's facts as `key=value(source)` cells. Pure so the line
/// contract is unit-testable without capturing stdout. Every source is a
/// fixed token; a table price carries the table date as `source:date`.
fn model_facts_line(cell: &ModelCell, dates: &PriceTableDates) -> String {
    let window = cell.context_window.map_or_else(
        || "context_window=none".to_string(),
        |tokens| format!("context_window={tokens}(model-config)"),
    );
    let fill = cell.fill.map_or_else(
        || "fill=none".to_string(),
        |fill| format!("fill={}({})", fill.tokens, fill.source.as_str()),
    );
    let prices: Vec<String> = cell
        .price_fields()
        .into_iter()
        .map(|(dimension, value, source)| price_cell(&dimension.config_key(), value, source, dates))
        .collect();
    format!(
        "  {nickname:<20} {window} {fill} {prices}",
        nickname = cell.nickname,
        prices = prices.join(" "),
    )
}

/// `key=value(source)` for one price field, or `key=unknown` when no source
/// prices it.
fn price_cell(
    key: &str,
    value: Option<f64>,
    source: PriceSource,
    dates: &PriceTableDates,
) -> String {
    let Some(value) = value else {
        return format!("{key}=unknown");
    };
    match dates.date_for(source) {
        Some(date) => format!("{key}={value}({}:{date})", source.as_str()),
        None => format!("{key}={value}({})", source.as_str()),
    }
}

/// Render one line per failure class: the resolved retry/fallback pair and the
/// layer that supplied it.
fn render_class_cells(cells: &[ClassPolicyCell]) {
    println!("\nretry class policy (baked defaults + [retry.classes] counts):");
    for cell in cells {
        println!("{}", class_line(cell));
    }
}

fn class_line(cell: &ClassPolicyCell) -> String {
    format!(
        "  {class:<19} retry={retry:<3} fallback={fallback:<5} source={source}",
        class = class_name(cell.class),
        retry = cell.retry_cap,
        fallback = cell.fallback,
        source = class_source_tag(cell.source),
    )
}

/// Render one line per resolved-tuning row: each provider entry, then each
/// model that sets its own first-content timeout (one line per seat for a
/// pooled model).
fn render_tuning_cells(rows: &[TuningRow]) {
    println!("\nresolved tuning (model > provider > pool > global > default):");
    if rows.is_empty() {
        println!("  (no [providers] entries)");
        return;
    }
    for row in rows {
        println!("{}", tuning_line(row));
    }
}

/// Format one tuning row as `key=value(source)` cells. Pure so the line
/// contract is unit-testable without capturing stdout.
fn tuning_line(row: &TuningRow) -> String {
    let [failures, cooldown, rpm, request, first_byte] = tuning_cells(&row.tuning);
    format!(
        "  {kind:<8} {target:<24} {failures} {cooldown} {rpm} {request} {first_byte}",
        kind = tuning_kind(row.kind),
        target = row.target,
    )
}

/// The table a tuning row's target names, as its render token.
pub(crate) const fn tuning_kind(kind: TuningTargetKind) -> &'static str {
    match kind {
        TuningTargetKind::Provider => "provider",
        TuningTargetKind::Model => "model",
    }
}

/// The five resolved tuning cells as `key=value(source)`, in render order. A
/// disabled breaker renders `off`; an unset RPM cap or timeout renders `none`.
pub(crate) fn tuning_cells(t: &ResolvedTuning) -> [String; 5] {
    let failures = Resolved {
        value: match t.circuit_failures.value {
            BreakerThreshold::Disabled => "off".to_string(),
            BreakerThreshold::After(n) => n.to_string(),
        },
        source: t.circuit_failures.source,
    };
    [
        cell("circuit_failures", &failures),
        cell("circuit_cooldown_ms", &t.circuit_cooldown_ms),
        optional_cell("rpm_limit", &t.rpm_limit),
        optional_cell("request_timeout_ms", &t.request_timeout_ms),
        optional_cell(
            "stream_first_byte_timeout_ms",
            &t.stream_first_byte_timeout_ms,
        ),
    ]
}

/// The cells a target's own model, provider or pool tier sets, each as
/// `key=value (source)`, in render order. A `[retry]` value or a shipped
/// default applies to every target alike, so it is not one of them.
pub(crate) fn tuning_overrides(t: &ResolvedTuning) -> Vec<String> {
    let sources = [
        t.circuit_failures.source,
        t.circuit_cooldown_ms.source,
        t.rpm_limit.source,
        t.request_timeout_ms.source,
        t.stream_first_byte_timeout_ms.source,
    ];
    tuning_cells(t)
        .into_iter()
        .zip(sources)
        .filter(|(_, source)| {
            !matches!(source, TuningSource::Global | TuningSource::ShippedDefault)
        })
        .map(|(cell, source)| {
            let suffix = format!("({})", source.as_str());
            let bare = cell.strip_suffix(&suffix).unwrap_or(&cell);
            format!("{bare} {suffix}")
        })
        .collect()
}

/// `key=value(source)` for one resolved cell.
fn cell<T: Display>(key: &str, resolved: &Resolved<T>) -> String {
    format!("{key}={}({})", resolved.value, resolved.source.as_str())
}

/// [`cell`] for an optional value; `None` renders `none`.
fn optional_cell<T: Display + Copy>(key: &str, resolved: &Resolved<Option<T>>) -> String {
    let value = resolved
        .value
        .map_or_else(|| "none".to_string(), |v| v.to_string());
    cell(
        key,
        &Resolved {
            value,
            source: resolved.source,
        },
    )
}

/// Render one line per config-derived capability-override cell: its target
/// spec, capability key, verdict, and the source layer that set it. Learned
/// negatives are runtime state and never appear in this config-derived view,
/// so an empty layer renders empty rather than erroring.
fn render_capability_cells(cells: &[OverrideRow]) {
    println!("\ncapability cells (config-derived override layer):");
    if cells.is_empty() {
        println!("  (no capability overrides)");
        return;
    }
    for cell in cells {
        println!("{}", capability_line(cell));
    }
}

/// Format one capability cell's render line. Pure so the line contract --
/// the target/capability columns and the source tag -- is unit-testable
/// without capturing stdout.
fn capability_line(cell: &OverrideRow) -> String {
    format!(
        "  {target:<24} {capability:<24} verdict={verdict:<15} source={source}",
        target = cell.target_spec,
        capability = cell.capability_key,
        verdict = verdict_tag(cell.verdict),
        source = CAPABILITY_SOURCE_TAG,
    )
}

/// The grep-friendly tag for a capability cell's source layer. Every
/// config-derived cell comes from `[capability.overrides]`, so this is the
/// SAME `override` token the routing filter emits on its skip log: an
/// operator reading the effective view and an operator reading a route-away
/// log see one vocabulary.
const CAPABILITY_SOURCE_TAG: &str = "override";

/// The grep-friendly tag for a capability cell's verdict.
const fn verdict_tag(verdict: OverrideVerdict) -> &'static str {
    match verdict {
        OverrideVerdict::RouteAway => "route-away",
        OverrideVerdict::ForceSupported => "force-supported",
    }
}

/// The grep-friendly tag for a class policy's winning layer.
const fn class_source_tag(source: ClassPolicySource) -> &'static str {
    match source {
        ClassPolicySource::Config => "config",
        ClassPolicySource::BakedDefault => "baked-default",
    }
}

/// The kebab-case config token for a failure class (matches the
/// key an operator writes under `[retry.classes]`).
const fn class_name(class: routectl_router::class_policy::ConfigFailureClass) -> &'static str {
    use routectl_router::class_policy::ConfigFailureClass as C;
    match class {
        C::RateLimited => "rate-limited",
        C::Auth => "auth",
        C::BadRequest => "bad-request",
        C::ContentPolicy => "content-policy",
        C::ContextWindow => "context-window",
        C::ServerError => "server-error",
        C::Timeout => "timeout",
        C::NetworkError => "network-error",
        C::Overloaded => "overloaded",
        C::FeatureUnsupported => "feature-unsupported",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use routectl_router::{Config, PricingConfig};

    #[test]
    fn the_timeout_line_reports_an_inherited_network_error_cap_as_config() {
        let rows: [(&str, &str, &str); 3] = [
            (
                "no count",
                "",
                "retry=3   fallback=true  source=baked-default",
            ),
            (
                "inherited count",
                "network-error = 0\n",
                "retry=0   fallback=true  source=config",
            ),
            (
                "inherited default value",
                "network-error = 3\n",
                "retry=3   fallback=true  source=config",
            ),
        ];
        for (name, classes, expected) in rows {
            let config: Config = toml::from_str(&format!(
                "[retry]\nmax_attempts = 3\n[retry.classes]\n{classes}"
            ))
            .expect("valid config");

            let view = derive_effective_view(&config, None, None);

            let line = view
                .classes
                .iter()
                .map(class_line)
                .find(|l| l.trim_start().starts_with("timeout "))
                .expect("a timeout line");
            assert_eq!(
                line.split_once("timeout").map(|(_, r)| r.trim()),
                Some(expected),
                "{name}"
            );
        }
    }

    #[test]
    fn the_settings_block_describes_the_buffer_the_config_was_loaded_from() {
        // Arrange: load a file that sets `server.port`, then replace the
        // file with one that does not.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        let version = routectl_router::CURRENT_CONFIG_VERSION;
        std::fs::write(
            &path,
            format!("version = {version}\n[server]\nport = 9011\n"),
        )
        .expect("write config");
        let loaded = crate::server::load_effective_config(&path).expect("config loads");
        std::fs::write(&path, format!("version = {version}\n")).expect("replace config");

        // Act
        let lines = settings_block(&loaded).expect("settings render");

        // Assert: value and source both describe the loaded revision.
        assert!(
            lines.iter().any(|l| l == "  server.port=9011(file)"),
            "lines:\n{lines:#?}"
        );
    }

    #[test]
    fn capability_line_carries_source_tag_for_seeded_override_cell() {
        // Arrange: a seeded config-derived override cell (route-away via a
        // `[capability.overrides.<spec>]` entry).
        let cell = OverrideRow {
            target_spec: "anthropic".to_string(),
            capability_key: "web_search".to_string(),
            verdict: OverrideVerdict::RouteAway,
        };

        // Act
        let line = capability_line(&cell);

        // Assert: the line names the cell and tags the winning source with
        // the routing filter's `override` token.
        assert!(line.contains("anthropic"), "line: {line}");
        assert!(line.contains("web_search"), "line: {line}");
        assert!(line.contains("verdict=route-away"), "line: {line}");
        assert!(line.contains("source=override"), "line: {line}");
    }

    /// One config in which every tier supplies at least one cell: a provider
    /// key on `tuned`, a pool key inherited by its untuned member `seat-b`,
    /// an explicit `[retry]` global, a model's own first-content override,
    /// and the shipped defaults for whatever nothing sets.
    fn every_tier_config() -> Config {
        toml::from_str(
            r#"
version = 2

[providers.tuned]
format = "openai-chat"
base_url = "https://tuned.example/v1"
credential = "env://K"
auth = "bearer"
circuit_failures = 0
rpm_limit = 30

[providers.seat-b]
format = "openai-chat"
base_url = "https://seat.example/v1"
credential = "env://K"
auth = "bearer"

[pools.team]
members = ["seat-b"]
circuit_cooldown_ms = 45000
rpm_limit = 12

[retry]
request_timeout_ms = 900000

[models.slow]
provider = "team"
upstream = "u"
stream_first_byte_timeout_ms = 70000

[models.plain]
provider = "tuned"
upstream = "u"
"#,
        )
        .expect("valid config")
    }

    fn rendered_lines() -> Vec<String> {
        let view = derive_effective_view(&every_tier_config(), None, None);
        view.tuning.iter().map(tuning_line).collect()
    }

    #[test]
    fn tuning_lines_are_one_per_provider_then_per_model_override() {
        let lines = rendered_lines();

        let heads: Vec<Vec<&str>> = lines
            .iter()
            .map(|l| l.split_whitespace().take(2).collect())
            .collect();
        assert_eq!(
            heads,
            [
                ["provider", "seat-b"],
                ["provider", "tuned"],
                ["model", "slow#seat-b"],
            ]
        );
    }

    #[test]
    fn tuning_lines_tag_each_cell_with_the_tier_that_supplied_it() {
        let lines = rendered_lines();
        let cells = |i: usize| -> Vec<&str> { lines[i].split_whitespace().skip(2).collect() };

        assert_eq!(
            cells(0),
            [
                "circuit_failures=5(default)",
                "circuit_cooldown_ms=45000(pool)",
                "rpm_limit=12(pool)",
                "request_timeout_ms=900000(global)",
                "stream_first_byte_timeout_ms=300000(default)",
            ],
            "pool member seat-b"
        );
        assert_eq!(
            cells(1),
            [
                "circuit_failures=off(provider)",
                "circuit_cooldown_ms=60000(default)",
                "rpm_limit=30(provider)",
                "request_timeout_ms=900000(global)",
                "stream_first_byte_timeout_ms=300000(default)",
            ],
            "standalone provider tuned"
        );
        assert_eq!(
            cells(2),
            [
                "circuit_failures=5(default)",
                "circuit_cooldown_ms=45000(pool)",
                "rpm_limit=12(pool)",
                "request_timeout_ms=900000(global)",
                "stream_first_byte_timeout_ms=70000(model)",
            ],
            "model slow on pool team, seat seat-b"
        );
    }

    #[test]
    fn an_unlimited_rpm_cell_renders_none() {
        let config: Config = toml::from_str(
            r#"
version = 2

[providers.free]
format = "openai-chat"
base_url = "https://free.example/v1"
credential = "env://K"
auth = "bearer"
"#,
        )
        .expect("valid config");
        let view = derive_effective_view(&config, None, None);

        let line = tuning_line(&view.tuning[0]);

        assert!(line.contains(" rpm_limit=none(default) "), "line: {line}");
    }

    /// A config whose `opus` model takes one price from each source: output
    /// from `[models.X.pricing]`, input from the refreshed table, the 1h
    /// write derived, the rest unknown; with a configured window and fill.
    fn priced_config() -> Config {
        toml::from_str(
            r#"
version = 2

[providers.anthropic]
format = "anthropic-messages"
base_url = "https://api.anthropic.com"
credential = "env://K"
auth = "x-api-key"

[providers.compat]
format = "openai-chat"
base_url = "https://compat.example/v1"
credential = "env://K"
auth = "bearer"

[models.opus]
provider = "anthropic"
upstream = "claude-opus-4-8"
context_window = 200000
max_output_tokens = 12000

[models.opus.pricing]
output_per_mtok = 30.0

[models.glm]
provider = "compat"
upstream = "glm-5"
"#,
        )
        .expect("valid config")
    }

    /// A table pricing `claude-opus-4-8` under the first-party provider and
    /// `glm-5` under a host-matched provider whose id and host are planted
    /// strings no render may echo.
    fn table(date: &str, opus_input: f64) -> PriceTable {
        let json = serde_json::json!({
            "schema_version": 1,
            "generated_at": date,
            "providers": [
                {
                    "id": "anthropic",
                    "models": [{ "id": "claude-opus-4-8", "input": opus_input, "output": 99.0 }],
                },
                {
                    "id": "planted-provider-id",
                    "api_host": "https://compat.example/v1",
                    "models": [{ "id": "glm-5", "input": 1.0 }],
                },
            ],
        });
        routectl_router::prices::parse_and_validate(&serde_json::to_vec(&json).expect("json"))
            .expect("valid table")
    }

    fn facts_lines(refreshed: Option<&PriceTable>, shipped: Option<&PriceTable>) -> Vec<String> {
        let view = derive_effective_view(&priced_config(), refreshed, shipped);
        view.models
            .iter()
            .map(|cell| model_facts_line(cell, &view.price_tables))
            .collect()
    }

    #[test]
    fn model_facts_line_names_every_source_and_the_table_date() {
        let refreshed = table("2026-11-05", 5.0);
        let shipped = table("2026-10-01", 4.0);

        let lines = facts_lines(Some(&refreshed), Some(&shipped));

        let opus = lines
            .iter()
            .find(|l| l.split_whitespace().next() == Some("opus"))
            .expect("opus line");
        assert_eq!(
            opus.split_whitespace().skip(1).collect::<Vec<_>>(),
            [
                "context_window=200000(model-config)",
                "fill=12000(model-config)",
                "input_per_mtok=5(refreshed:2026-11-05)",
                "output_per_mtok=30(model-config)",
                "cache_read_per_mtok=unknown",
                "cache_write_5m_per_mtok=unknown",
                "cache_write_1h_per_mtok=10(derived)",
            ]
        );
    }

    #[test]
    fn cache_write_prices_render_in_duration_order_with_their_sources() {
        let mut config = priced_config();
        config.models.get_mut("glm").expect("glm").pricing = Some(PricingConfig {
            cache_write_5m_per_mtok: Some(3.75),
            cache_write_per_mtok: Some(
                [("1h", 6.0), ("30m", 4.5)]
                    .map(|(key, rate)| (key.to_string(), rate))
                    .into(),
            ),
            ..PricingConfig::default()
        });
        let view = derive_effective_view(&config, None, None);

        let glm = view
            .models
            .iter()
            .find(|m| m.nickname == "glm")
            .expect("glm cell");
        let line = model_facts_line(glm, &view.price_tables);

        assert_eq!(
            line.split_whitespace().skip(3).collect::<Vec<_>>(),
            [
                "input_per_mtok=unknown",
                "output_per_mtok=unknown",
                "cache_read_per_mtok=unknown",
                "cache_write_5m_per_mtok=3.75(model-config)",
                "cache_write_per_mtok.30m=4.5(model-config)",
                "cache_write_1h_per_mtok=6(model-config)",
            ]
        );
    }

    #[test]
    fn a_shipped_only_price_carries_the_shipped_date_and_an_unset_window_reads_none() {
        let shipped = table("2026-10-01", 4.0);

        let lines = facts_lines(None, Some(&shipped));

        let glm = lines
            .iter()
            .find(|l| l.split_whitespace().next() == Some("glm"))
            .expect("glm line");
        assert_eq!(
            glm.split_whitespace().skip(1).collect::<Vec<_>>(),
            [
                "context_window=none",
                "fill=none",
                "input_per_mtok=1(shipped:2026-10-01)",
                "output_per_mtok=unknown",
                "cache_read_per_mtok=unknown",
                "cache_write_5m_per_mtok=unknown",
                "cache_write_1h_per_mtok=unknown",
            ]
        );
    }

    #[test]
    fn an_anthropic_shape_model_with_no_configured_fill_reads_the_default() {
        let mut config = priced_config();
        config
            .models
            .get_mut("opus")
            .expect("opus")
            .max_output_tokens = None;
        let view = derive_effective_view(&config, None, None);

        let opus = view
            .models
            .iter()
            .find(|m| m.nickname == "opus")
            .expect("opus");
        let line = model_facts_line(opus, &view.price_tables);

        assert!(line.contains(" fill=64000(default) "), "line: {line}");
    }

    #[test]
    fn table_dates_text_names_each_table_or_none() {
        let refreshed = table("2026-11-05", 5.0);
        let rows = [
            (
                "both absent",
                None,
                "refreshed table none, shipped table none",
            ),
            (
                "refreshed present",
                Some(&refreshed),
                "refreshed table 2026-11-05, shipped table none",
            ),
        ];
        for (name, refreshed, expected) in rows {
            let view = derive_effective_view(&priced_config(), refreshed, None);
            assert_eq!(table_dates_text(&view.price_tables), expected, "{name}");
        }
    }

    #[test]
    fn no_table_provider_string_reaches_the_rendered_facts() {
        let refreshed = table("2026-11-05", 5.0);

        let lines = facts_lines(Some(&refreshed), None);

        let glm = lines
            .iter()
            .find(|l| l.split_whitespace().next() == Some("glm"))
            .expect("glm line");
        assert!(
            glm.contains("input_per_mtok=1(refreshed:2026-11-05)"),
            "the planted provider must be the one that priced glm: {glm}"
        );
        for line in &lines {
            assert!(!line.contains("planted-provider-id"), "line: {line}");
            assert!(!line.contains("compat.example"), "line: {line}");
        }
    }
}
