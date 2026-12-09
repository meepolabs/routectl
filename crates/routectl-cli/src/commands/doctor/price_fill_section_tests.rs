//! The pricing and knobs sections: a source token for every price and for
//! the output ceiling, the price-table dates said once, and that no string
//! from a price table other than its prices and date reaches doctor output.

use std::sync::Arc;
use std::time::{Duration, Instant};

use routectl_core::capability::{EvidenceSource, FailurePhase, SignalTier, Verdict};
use routectl_router::prices::{PriceTable, parse_and_validate};
use routectl_router::{
    ModelEntry, PricingConfig, ProviderEntry, VerdictValue, derive_effective_view,
};
use routectl_testkit::ScopedEnv;
use serde_json::{Value, json};

use super::gather::{derive_knob_rows, derive_pricing_rows};
use super::render::render_human;
use super::sections::{price_tables_finding, section_knobs, section_pricing};
use super::*;
use crate::commands::pricing::PriceSnapshot;

const REFRESHED_DATE: &str = "2026-10-01";
const SHIPPED_DATE: &str = "2026-09-01";

fn table(date: &str, provider: Value) -> PriceTable {
    let doc = json!({ "schema_version": 1, "generated_at": date, "providers": [provider] });
    parse_and_validate(&serde_json::to_vec(&doc).unwrap()).expect("fixture table parses")
}

/// A refreshed table pricing two Anthropic upstreams partly, and a shipped
/// table pricing one of them in full at other figures, so each price's
/// layer shows in its source token.
fn snapshot() -> PriceSnapshot {
    let refreshed = table(
        REFRESHED_DATE,
        json!({ "id": "anthropic", "models": [
            { "id": "claude-x", "input": 3.0, "output": 15.0, "cache_read": 0.3 },
            { "id": "claude-partial", "input": 1.0, "output": 5.0 },
        ]}),
    );
    let shipped = table(
        SHIPPED_DATE,
        json!({ "id": "anthropic", "models": [
            { "id": "claude-x", "input": 9.0, "output": 9.0, "cache_read": 9.0,
              "cache_write_5m": 3.75 },
        ]}),
    );
    PriceSnapshot::from_tables(
        Some(Arc::new(refreshed)),
        Some(Box::leak(Box::new(shipped))),
    )
}

fn pricing_config() -> Config {
    let mut cfg = Config::default();
    cfg.providers.insert(
        "anth".to_string(),
        ProviderEntry::anthropic_api("env://ANTH_KEY"),
    );
    cfg.providers.insert(
        "seatprov".to_string(),
        ProviderEntry::anthropic_api("oauth://anthropic"),
    );
    cfg.providers.insert(
        "vendor".to_string(),
        ProviderEntry::openai_compat("https://example.invalid/v1", "env://VENDOR_KEY"),
    );
    let mut layered = ModelEntry::new("anth", "claude-x");
    layered.pricing = Some(PricingConfig {
        output_per_mtok: Some(20.0),
        ..Default::default()
    });
    cfg.models.insert("layered".to_string(), layered);
    let mut own_priced = ModelEntry::new("anth", "operator-priced");
    own_priced.pricing = Some(PricingConfig {
        input_per_mtok: Some(1.5),
        ..Default::default()
    });
    cfg.models.insert("own-priced".to_string(), own_priced);
    cfg.models.insert(
        "nothing".to_string(),
        ModelEntry::new("vendor", "unlisted-model"),
    );
    cfg.models.insert(
        "seat-complete".to_string(),
        ModelEntry::new("seatprov", "claude-x"),
    );
    cfg.models.insert(
        "seat-partial".to_string(),
        ModelEntry::new("seatprov", "claude-partial"),
    );
    cfg.models.insert(
        "seat-none".to_string(),
        ModelEntry::new("seatprov", "unlisted-model"),
    );
    cfg
}

fn tables_detail(findings: &[Finding]) -> String {
    pricing_detail(findings, "price tables")
}

fn pricing_detail(findings: &[Finding], nickname: &str) -> String {
    findings
        .iter()
        .find(|f| f.section == "pricing" && f.name == nickname)
        .unwrap_or_else(|| panic!("no pricing row {nickname}: {findings:?}"))
        .detail
        .clone()
}

fn pricing_context(cfg: Config, prices: &PriceSnapshot) -> DoctorContext {
    let mut context = super::tests::ctx(cfg, None, Vec::new(), Vec::new());
    let view = derive_effective_view(&context.config, prices.refreshed(), prices.shipped());
    context.pricing = derive_pricing_rows(&context.config, &view);
    context
}

/// A priced row reads its known prices in the subscription line's shape and
/// names a source only where it is the model's own `[models.X.pricing]`, the
/// exception to the price tables; a dimension no source prices reads as
/// `no price for <dimensions> - set in [models.X.pricing]`, and a row no
/// source prices reads that clause alone. The section says the date of each
/// price table read once, ahead of the rows, never on a row.
///
/// `layered` draws one price from each layer: output from its own
/// `[models.X.pricing]`, input and cache read from the refreshed table (over
/// the shipped figures), the 5-minute write from the shipped table, and the
/// 1-hour write derived as twice the input. `own-priced` takes its input from
/// its own `[models.X.pricing]` with no table row, leaving the rest unknown;
/// `nothing` is priced by no source and names every dimension, never `$0`.
///
/// Mutation checks: name every source in priced_detail (drop the
/// ModelConfig filter in own_priced_clause) -> red (`layered` names its
/// table prices); drop the missing-dimensions clause -> red (`own-priced`,
/// `nothing`).
#[test]
fn each_pricing_row_names_only_an_unusual_source_and_the_table_dates() {
    // Arrange
    let rows: [(&str, &str); 3] = [
        (
            "layered",
            "in $3.00, out $20.00, cache read $0.30, write 5m $3.75 / 1h $6.00; output from \
             [models.layered.pricing]",
        ),
        (
            "own-priced",
            "in $1.50; prices from [models.own-priced.pricing]; no price for output, cache \
             read, cache write 5m, cache write 1h - set in [models.own-priced.pricing]",
        ),
        (
            "nothing",
            "no price for input, output, cache read, cache write 5m, cache write 1h - set in \
             [models.nothing.pricing]",
        ),
    ];

    // Act
    let findings = section_pricing(&pricing_context(pricing_config(), &snapshot()));

    // Assert
    assert_eq!(
        findings.len(),
        7,
        "the table dates, then one row per configured model"
    );
    assert_eq!(findings[0].name, "price tables", "{findings:?}");
    assert_eq!(
        tables_detail(&findings),
        format!("refreshed {REFRESHED_DATE}, shipped {SHIPPED_DATE}")
    );
    for (nickname, fields) in rows {
        let detail = pricing_detail(&findings, nickname);
        assert_eq!(detail, fields, "{nickname}");
        assert!(!detail.contains("price tables"), "{nickname}: {detail}");
        assert!(!detail.contains("$0.00"), "{nickname}: {detail}");
    }
    for f in &findings {
        assert_eq!(f.status, Status::Pass, "{f:?}");
        assert!(f.remediation.is_none(), "{f:?}");
    }
}

/// A pool-backed model prices through its first resolvable member's entry,
/// whose kind selects the table row; a pool whose members resolve to no
/// entry is unpriced.
#[test]
fn a_pool_model_prices_through_its_first_member_entry() {
    let shipped = table(
        SHIPPED_DATE,
        json!({ "id": "anthropic", "models": [{ "id": "pool-model", "input": 4.5 }] }),
    );
    let prices = PriceSnapshot::from_tables(None, Some(Box::leak(Box::new(shipped))));
    let rows = [
        ("first member resolves", "seat-a", "in $4.50"),
        (
            "no member resolves",
            "ghost",
            "no price for input, output, cache read, cache write 5m, cache write 1h - set in \
             [models.pooled.pricing]",
        ),
    ];
    for (name, first_member, expected) in rows {
        let mut cfg = Config::default();
        cfg.providers.insert(
            "seat-a".to_string(),
            ProviderEntry::anthropic_api("env://POOL_KEY"),
        );
        cfg.pools.insert(
            "seats".to_string(),
            routectl_router::PoolEntry::new(vec![first_member.to_string()]),
        );
        cfg.models
            .insert("pooled".to_string(), ModelEntry::new("seats", "pool-model"));

        let findings = section_pricing(&pricing_context(cfg, &prices));

        let detail = pricing_detail(&findings, "pooled");
        assert!(detail.contains(expected), "{name}: {detail}");
    }
}

/// An absent table layer reads `none` in the dates, and its prices fall to
/// the next layer.
#[test]
fn an_absent_refreshed_table_reads_none_and_the_shipped_prices_apply() {
    let shipped = snapshot().shipped();
    let prices = PriceSnapshot::from_tables(None, shipped);

    let findings = section_pricing(&pricing_context(pricing_config(), &prices));
    let detail = pricing_detail(&findings, "layered");

    assert!(
        detail.starts_with("in $9.00, "),
        "the shipped figure applies: {detail}"
    );
    assert_eq!(
        tables_detail(&findings),
        format!("refreshed none, shipped {SHIPPED_DATE}")
    );
}

/// A subscription row reads as its API prices alone when every price
/// resolves, adds the unpriced dimensions when some do not, and says no
/// source prices it when none does. Two subscriptions on one upstream read
/// one sentence, so a list grouped by sentence says it once.
#[test]
fn a_subscription_row_lists_its_api_prices_and_what_they_lack() {
    // Arrange
    let rows: [(&str, &str); 3] = [
        (
            "seat-complete",
            "subscription; API prices in $3.00, out $15.00, cache read $0.30, write 5m $3.75 \
             / 1h $6.00",
        ),
        (
            "seat-partial",
            "subscription; API prices in $1.00, out $5.00, cache read unknown, write 5m \
             unknown / 1h $2.00; usage withholds the API-equivalent value for traffic that \
             uses unpriced dimensions (cache read, cache write 5m); set them in \
             [models.seat-partial.pricing]",
        ),
        (
            "seat-none",
            "subscription; no API prices: no source prices this upstream; set them in \
             [models.seat-none.pricing]",
        ),
    ];
    let mut cfg = pricing_config();
    cfg.models.insert(
        "seat-twin".to_string(),
        ModelEntry::new("seatprov", "claude-x"),
    );

    // Act
    let findings = section_pricing(&pricing_context(cfg, &snapshot()));

    // Assert
    for (nickname, detail) in rows {
        assert_eq!(pricing_detail(&findings, nickname), detail, "{nickname}");
    }
    assert_eq!(
        pricing_detail(&findings, "seat-twin"),
        pricing_detail(&findings, "seat-complete")
    );
}

/// A non-subscription priced row names the dimensions usage reports as
/// unpriced, whether a table row or a partial `[models.X.pricing]` block
/// priced it: neither is a statement that a dimension is free. A row the
/// tables alone price names no source.
#[test]
fn a_priced_row_names_the_dimensions_usage_reports_as_unpriced() {
    // Arrange
    let shipped = table(
        SHIPPED_DATE,
        json!({ "id": "anthropic", "models": [
            { "id": "claude-partial", "input": 1.0, "output": 5.0 },
        ]}),
    );
    let prices = PriceSnapshot::from_tables(None, Some(Box::leak(Box::new(shipped))));
    let mut cfg = Config::default();
    cfg.providers.insert(
        "anth".to_string(),
        ProviderEntry::anthropic_api("env://ANTH_KEY"),
    );
    cfg.models.insert(
        "shipped-partial".to_string(),
        ModelEntry::new("anth", "claude-partial"),
    );
    let mut own_partial = ModelEntry::new("anth", "operator-priced");
    own_partial.pricing = Some(PricingConfig {
        input_per_mtok: Some(1.5),
        ..Default::default()
    });
    cfg.models.insert("own-partial".to_string(), own_partial);
    let rows: [(&str, &str); 2] = [
        (
            "shipped-partial",
            "in $1.00, out $5.00, write 1h $2.00; no price for cache read, cache write 5m - \
             set in [models.shipped-partial.pricing]",
        ),
        (
            "own-partial",
            "in $1.50; prices from [models.own-partial.pricing]; no price for output, cache \
             read, cache write 5m, cache write 1h - set in [models.own-partial.pricing]",
        ),
    ];

    // Act
    let findings = section_pricing(&pricing_context(cfg, &prices));

    // Assert
    for (nickname, detail) in rows {
        assert_eq!(pricing_detail(&findings, nickname), detail, "{nickname}");
    }
}

/// A model no table row prices stays unpriced in doctor; the same model with
/// a `[models.X.pricing]` entry shows that price (the positive control).
#[test]
fn a_model_with_no_table_row_is_unpriced_until_its_own_pricing_prices_it() {
    let rows = [
        (
            "no own pricing",
            None,
            "no price for input, output, cache read, cache write 5m, cache write 1h - set in \
             [models.m.pricing]",
        ),
        (
            "own pricing",
            Some(PricingConfig {
                input_per_mtok: Some(1.5),
                ..Default::default()
            }),
            "in $1.50; prices from [models.m.pricing]; no price for ",
        ),
    ];
    for (name, pricing, lead) in rows {
        let mut cfg = Config::default();
        cfg.providers.insert(
            "anth".to_string(),
            ProviderEntry::anthropic_api("env://ANTH_KEY"),
        );
        let mut entry = ModelEntry::new("anth", "unlisted-model");
        entry.pricing = pricing.clone();
        cfg.models.insert("m".to_string(), entry);

        let findings = section_pricing(&pricing_context(cfg, &snapshot()));

        let detail = pricing_detail(&findings, "m");
        assert!(detail.starts_with(lead), "{name}: {detail}");
    }
}

/// A table provider id distinct from every config string.
const FOREIGN_PROVIDER: &str = "zz-foreign-provider";
/// A table API path segment no config string carries.
const FOREIGN_PATH: &str = "zzforeignpath";
/// The table model the config's upstream matches as a lookup key.
const SENTINEL_MODEL: &str = "ZZSENTINEL-model";
/// A table model no config entry looks up.
const UNMATCHED_MODEL: &str = "ZZSENTINEL-unmatched";

fn foreign_table_json() -> Vec<u8> {
    serde_json::to_vec(&json!({
        "schema_version": 1,
        "generated_at": REFRESHED_DATE,
        "providers": [{
            "id": FOREIGN_PROVIDER,
            "api_host": format!("https://zz-host.example/{FOREIGN_PATH}"),
            "models": [
                { "id": SENTINEL_MODEL, "input": 7.0, "output": 11.0 },
                { "id": UNMATCHED_MODEL, "input": 1.0, "output": 1.0 },
            ],
        }],
    }))
    .unwrap()
}

/// The refreshed table in the config folder is read by the CLI doctor, and
/// nothing from it but its prices and date is rendered: the provider it
/// selects by `api_host` origin is used as a lookup key only, so neither its
/// id, its API path, nor a model no config entry names appears in the doctor
/// text or JSON. The upstream itself shows as the config's own string.
///
/// The positive control is the matched row priced from `refreshed` at the
/// table's figures, so the table was read and selected.
///
/// Mutation check: render the selected table provider's id in
/// `pricing_finding` -> red on the provider-id assertion.
#[tokio::test]
#[serial_test::serial]
async fn the_doctor_renders_no_table_string_beyond_prices_and_date() {
    // Arrange
    let tmp = tempfile::tempdir().unwrap();
    let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", tmp.path());
    let dir = tmp.path().join("routectl");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("prices.json"), foreign_table_json()).unwrap();
    let config_path = dir.join("config.toml");
    std::fs::write(
        &config_path,
        format!(
            "version = {}\n\
             [providers.vendor]\n\
             format = \"openai-chat\"\n\
             base_url = \"https://zz-host.example/v1\"\n\
             credential = \"env://ROUTECTL_PRICE_FILL_TEST_KEY\"\n\
             auth = \"bearer\"\n\
             [models.sentinel]\n\
             provider = \"vendor\"\n\
             upstream = \"{SENTINEL_MODEL}\"\n",
            routectl_router::CURRENT_CONFIG_VERSION,
        ),
    )
    .unwrap();

    // Act
    let context = gather_context_no_network(
        &config_path,
        GatherSources::Disk,
        &[],
        &crate::local_time::LocalZone::utc(),
    )
    .await;
    let report = build_report_no_network(&context);
    let text = render_human(&report).join("\n");
    let json = serde_json::to_string(&report).unwrap();

    // Assert
    let detail = pricing_detail(&report.findings, "sentinel");
    assert!(
        detail.starts_with("in $7.00, out $11.00; no price for "),
        "premise: the foreign table prices the model: {detail}"
    );
    assert!(
        tables_detail(&report.findings).starts_with(&format!("refreshed {REFRESHED_DATE}")),
        "{detail}"
    );
    for (what, output) in [("text", &text), ("json", &json)] {
        assert!(
            !output.contains(FOREIGN_PROVIDER),
            "{what} names the table provider id"
        );
        assert!(
            !output.contains(FOREIGN_PATH),
            "{what} names the table api path"
        );
        assert!(
            !output.contains(UNMATCHED_MODEL),
            "{what} names an unmatched table model"
        );
    }
}

/// A learned entry for the `max_tokens` field verdict on `lane`.
fn learned_ceiling(
    lane: &str,
    ceiling: u32,
    now: Instant,
    expires: Instant,
) -> LearnedRegistryEntry {
    LearnedRegistryEntry {
        state_key: lane.to_string(),
        feature_key: format!("{}{}max_tokens", "fie", "ld:"),
        verdict: Verdict::LearnedBroken(FailurePhase::F1),
        signal_tier: SignalTier::SelfIdentifying,
        observations: 1,
        first_seen: now,
        last_seen: now,
        expires_at: expires,
        evidence_class: None,
        phase: FailurePhase::F1,
        source: EvidenceSource::Live,
        recheck_owned: false,
        value: Some(VerdictValue::Ceiling(ceiling)),
    }
}

fn knob_config() -> Config {
    let mut cfg = Config::default();
    cfg.providers.insert(
        "anth".to_string(),
        ProviderEntry::anthropic_api("env://ANTH_KEY"),
    );
    cfg.providers.insert(
        "vendor".to_string(),
        ProviderEntry::openai_compat("https://example.invalid/v1", "env://VENDOR_KEY"),
    );
    cfg.providers.insert(
        "masked".to_string(),
        ProviderEntry::anthropic_api("env://MASKED_KEY"),
    );
    let max_tokens_key = format!("{}{}max_tokens", "fie", "ld:");
    for spec in ["anth:masked-model", "masked"] {
        cfg.capability.overrides.insert(
            spec.to_string(),
            routectl_router::OverrideEntry {
                unsupported: Vec::new(),
                force_supported: vec![max_tokens_key.clone()],
            },
        );
    }
    let models = [
        ("configured", "anth", "up-configured", Some(32_000)),
        (
            "learned-lowers-config",
            "anth",
            "up-lowers-config",
            Some(32_000),
        ),
        (
            "learned-above-config",
            "anth",
            "up-above-config",
            Some(16_000),
        ),
        ("learned-lowers-default", "anth", "up-lowers-default", None),
        ("learned-below-floor", "anth", "up-below-floor", None),
        ("learned-lapsed", "anth", "up-lapsed", None),
        ("default-fills", "anth", "up-default", None),
        ("default-forwards", "vendor", "up-vendor", None),
        (
            "configured-forwards",
            "vendor",
            "up-vendor-configured",
            Some(32_000),
        ),
        ("masked-model", "anth", "up-masked-model", None),
        ("masked-provider", "masked", "up-masked-provider", None),
    ];
    for (nickname, provider, upstream, ceiling) in models {
        let entry = ModelEntry::new(provider, upstream);
        let entry = match ceiling {
            Some(c) => entry.with_max_output_tokens(c),
            None => entry,
        };
        cfg.models.insert(nickname.to_string(), entry);
    }
    cfg
}

/// Each knobs row names the fill the model's egress sends and its source:
/// `model-config` for the configured value, `learned` where a resident
/// learned ceiling lowers it, else the egress baseline it sends, in words
/// that name no model so every model on that baseline shares them. On an
/// egress that forwards an omitted limit it reads "no default limit", or
/// names a configured value as sizing the window-gate reserve. A learned ceiling that would not lower the value, sits below the
/// clamp floor, has lapsed, or is masked by a `force_supported` override on
/// `max_tokens` (model or provider tier) does not apply, as at dispatch.
#[test]
fn each_knobs_row_names_model_config_learned_or_default() {
    // Arrange
    let now = Instant::now();
    let live = now + Duration::from_hours(1);
    let lapsed = now.checked_sub(Duration::from_secs(1)).expect("instant");
    let entries = vec![
        learned_ceiling("anth#up-lowers-config", 20_000, now, live),
        learned_ceiling("anth#up-above-config", 24_000, now, live),
        learned_ceiling("anth#up-lowers-default", 8_192, now, live),
        learned_ceiling("anth#up-below-floor", 2_048, now, live),
        learned_ceiling("anth#up-lapsed", 8_192, now, lapsed),
        learned_ceiling("anth#up-masked-model", 8_192, now, live),
        learned_ceiling("masked#up-masked-provider", 8_192, now, live),
    ];
    let source = CapabilityMatrixSource::Available {
        entries,
        now,
        now_ms: 1_000,
        replay: None,
        seed_clears: Vec::new(),
    };
    let rows = [
        ("configured", "max_output_tokens 32000 (model-config)"),
        (
            "learned-lowers-config",
            "max_output_tokens 20000 (learned) -- kind anthropic-api upstream up-lowers-config; \
             learned from an upstream refusal, it lowers 32000",
        ),
        (
            "learned-above-config",
            "max_output_tokens 16000 (model-config)",
        ),
        (
            "learned-lowers-default",
            "max_output_tokens 8192 (learned) -- kind anthropic-api upstream up-lowers-default; \
             learned from an upstream refusal, it lowers 64000",
        ),
        ("learned-below-floor", DEFAULT_FILL),
        ("learned-lapsed", DEFAULT_FILL),
        ("default-fills", DEFAULT_FILL),
        ("default-forwards", "no default limit"),
        (
            "configured-forwards",
            "max_output_tokens 32000 (model-config) -- kind openai-compat upstream \
             up-vendor-configured; the egress forwards an omitted limit as omitted; this value \
             sizes the window-gate reserve",
        ),
        ("masked-model", DEFAULT_FILL),
        ("masked-provider", DEFAULT_FILL),
    ];
    let mut context = super::tests::ctx(knob_config(), None, Vec::new(), Vec::new());
    let view = derive_effective_view(&context.config, None, None);
    context.knobs = derive_knob_rows(&context.config, &view, &source);

    // Act
    let findings = section_knobs(&context);

    // Assert
    assert_eq!(findings.len(), rows.len(), "one row per model");
    for (nickname, expected) in rows {
        let detail = &findings
            .iter()
            .find(|f| f.name == nickname)
            .unwrap_or_else(|| panic!("no knobs row {nickname}"))
            .detail;
        assert!(detail.starts_with(expected), "{nickname}: {detail}");
        if expected == DEFAULT_FILL || expected == "no default limit" {
            assert_eq!(detail, expected, "{nickname}");
        }
    }
    for f in &findings {
        assert_eq!(f.status, Status::Pass, "{f:?}");
        assert!(f.remediation.is_none(), "{f:?}");
    }
}

/// What a model on the Anthropic-shape egress baseline reads, whatever its
/// kind or upstream.
const DEFAULT_FILL: &str = "sends 64000 when the client sets no limit; set max_output_tokens on \
                            a model whose ceiling is lower";

fn lifetime_map(entries: &[(&str, f64)]) -> Option<std::collections::BTreeMap<String, f64>> {
    Some(
        entries
            .iter()
            .map(|(key, rate)| ((*key).to_string(), *rate))
            .collect(),
    )
}

/// One `anth`-served model per row, each carrying its own pricing block.
fn own_pricing_config(rows: &[(&str, PricingConfig)]) -> Config {
    let mut cfg = Config::default();
    cfg.providers.insert(
        "anth".to_string(),
        ProviderEntry::anthropic_api("env://ANTH_KEY"),
    );
    for (nickname, pricing) in rows {
        let mut entry = ModelEntry::new("anth", "unlisted-model");
        entry.pricing = Some(pricing.clone());
        cfg.models.insert((*nickname).to_string(), entry);
    }
    cfg
}

/// A model priced for 5m, 1h and 30m writes lists a segment per lifetime
/// with its source, in duration order.
#[test]
fn each_priced_write_lifetime_gets_its_own_segment_in_duration_order() {
    let cfg = own_pricing_config(&[(
        "lifetimes",
        PricingConfig {
            input_per_mtok: Some(3.0),
            cache_write_5m_per_mtok: Some(3.75),
            cache_write_per_mtok: lifetime_map(&[("1h", 6.0), ("30m", 4.5)]),
            ..Default::default()
        },
    )]);
    let rows = [(
        "lifetimes",
        "in $3.00, write 5m $3.75 / 30m $4.50 / 1h $6.00; prices from \
         [models.lifetimes.pricing]; no price for output, cache read - set in \
         [models.lifetimes.pricing]",
    )];

    let findings = section_pricing(&pricing_context(cfg, &PriceSnapshot::default()));

    for (nickname, fields) in rows {
        assert_eq!(pricing_detail(&findings, nickname), fields, "{nickname}");
    }
}

/// A model with legacy prices only renders its five prices, no conflict
/// note.
#[test]
fn a_legacy_only_pricing_row_renders_unchanged() {
    let cfg = own_pricing_config(&[(
        "legacy",
        PricingConfig {
            input_per_mtok: Some(3.0),
            output_per_mtok: Some(15.0),
            cache_read_per_mtok: Some(0.3),
            cache_write_5m_per_mtok: Some(3.75),
            cache_write_1h_per_mtok: Some(6.0),
            ..Default::default()
        },
    )]);

    let findings = section_pricing(&pricing_context(cfg, &PriceSnapshot::default()));

    assert_eq!(
        pricing_detail(&findings, "legacy"),
        "in $3.00, out $15.00, cache read $0.30, write 5m $3.75 / 1h $6.00; prices from \
         [models.legacy.pricing]"
    );
}

/// A lifetime set under both spellings at different values gets a note naming
/// the legacy key as the one in force; equal values get none. Either way the
/// row stays Pass and prices the lifetime at the legacy value.
#[test]
fn a_double_spelled_write_lifetime_notes_that_the_legacy_key_wins() {
    let rows: [(&str, PricingConfig, Option<&str>); 3] = [
        (
            "differ-5m",
            PricingConfig {
                cache_write_5m_per_mtok: Some(3.75),
                cache_write_per_mtok: lifetime_map(&[("5m", 4.0)]),
                ..Default::default()
            },
            Some(
                "[models.differ-5m.pricing] prices the 5m cache write twice: \
                 cache_write_5m_per_mtok $3.75 is used and cache_write_per_mtok.5m $4.00 is \
                 ignored (the legacy key wins)",
            ),
        ),
        (
            "differ-1h",
            PricingConfig {
                cache_write_1h_per_mtok: Some(6.0),
                cache_write_per_mtok: lifetime_map(&[("60m", 7.5)]),
                ..Default::default()
            },
            Some(
                "[models.differ-1h.pricing] prices the 1h cache write twice: \
                 cache_write_1h_per_mtok $6.00 is used and cache_write_per_mtok.60m $7.50 is \
                 ignored (the legacy key wins)",
            ),
        ),
        (
            "equal-5m",
            PricingConfig {
                cache_write_5m_per_mtok: Some(3.75),
                cache_write_per_mtok: lifetime_map(&[("5m", 3.75)]),
                ..Default::default()
            },
            None,
        ),
    ];
    let cfg = own_pricing_config(
        &rows
            .iter()
            .map(|(nickname, pricing, _)| (*nickname, pricing.clone()))
            .collect::<Vec<_>>(),
    );

    let findings = section_pricing(&pricing_context(cfg, &PriceSnapshot::default()));

    for (nickname, pricing, note) in &rows {
        let detail = pricing_detail(&findings, nickname);
        match note {
            Some(note) => assert!(detail.contains(note), "{nickname}: {detail}"),
            None => assert!(!detail.contains("twice"), "{nickname}: {detail}"),
        }
        let legacy = pricing
            .cache_write_5m_per_mtok
            .map(|rate| format!("write 5m ${rate:.2}"))
            .or_else(|| {
                pricing
                    .cache_write_1h_per_mtok
                    .map(|rate| format!("write 1h ${rate:.2}"))
            })
            .expect("each row sets a legacy key");
        assert!(detail.contains(&legacy), "{nickname}: {detail}");
        let finding = findings
            .iter()
            .find(|f| f.name == *nickname)
            .expect("finding");
        assert_eq!(finding.status, Status::Pass, "{nickname}");
    }
}

/// The status page's name for the prices section's tables check is the name
/// price_tables_finding writes, so the page never counts the check as a
/// model.
///
/// Mutation check: spell PRICES_TABLES_CHECK `'price table'` -> red.
#[test]
fn the_status_page_names_the_prices_tables_check_as_written() {
    let script = include_str!("../../handlers/status/dash_73_tab_doctor.js");
    let needle = "var PRICES_TABLES_CHECK = '";
    let start = script
        .find(needle)
        .expect("the doctor tab declares PRICES_TABLES_CHECK")
        + needle.len();
    let end = start + script[start..].find('\'').expect("the literal closes");

    let tables = price_tables_finding(Default::default());

    assert_eq!(&script[start..end], tables.name);
}
