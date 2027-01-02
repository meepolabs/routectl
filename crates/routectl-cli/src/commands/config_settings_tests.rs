use std::collections::BTreeSet;

use routectl_router::Config;
use serde_json::Value as Json;

use super::{CODE_DEFAULTS, CodeDefault, DefaultScope, redacted_settings_lines};

fn lines_for(raw_text: &str) -> Vec<String> {
    let config: Config = toml::from_str(raw_text).expect("fixture config parses");
    redacted_settings_lines(&config, raw_text).expect("settings render")
}

/// `path=value(source)` -> (`path`, `source`).
fn path_and_source(line: &str) -> (&str, &str) {
    let line = line.trim_start();
    let (path, _) = line.split_once('=').expect("line has `=`");
    let source = line
        .rsplit_once('(')
        .and_then(|(_, tail)| tail.strip_suffix(')'))
        .expect("line ends with `(source)`");
    (path, source)
}

/// Sets about half of the keys of each block it touches; every other key
/// of those blocks keeps its code default.
const HALF_SET_FIXTURE: &str = r#"
version = 2

[server]
port = 9000
host = "127.0.0.1"

[retry]
max_attempts = 5
jitter_ms = 10
request_timeout_ms = 120000

[usage]
retention_days = 30

[cache]
normalize_tools = false

[capability]
decay_hours = 24
enabled = true
inferred_window_hours = 2

[providers.relay]
format = "openai-chat"
base_url = "https://relay.example/v1"
credential = "env://RELAY_KEY"
auth = "bearer"
rpm_limit = 60

[models.fast]
provider = "relay"
upstream = "fast-1"
"#;

#[test]
fn a_fixture_setting_half_the_keys_tags_each_set_key_file_and_each_unset_key_default() {
    let expected_file: BTreeSet<&str> = [
        "version",
        "server.port",
        "server.host",
        "retry.max_attempts",
        "retry.jitter_ms",
        "retry.request_timeout_ms",
        "usage.retention_days",
        "cache.normalize_tools",
        "capability.decay_hours",
        "capability.enabled",
        "capability.inferred_window_hours",
        "providers.relay.format",
        "providers.relay.base_url",
        "providers.relay.credential",
        "providers.relay.auth",
        "providers.relay.rpm_limit",
        "models.fast.provider",
        "models.fast.upstream",
    ]
    .into();
    let expected_default: BTreeSet<&str> = [
        "cache.auto_emit_top_level_breakpoint",
        "capability.essential",
        "reduction.enabled",
        "retry.backoff_multiplier",
        "retry.initial_backoff_ms",
        "retry.max_honored_retry_after_ms",
        "retry.probe_max_tokens",
        "server.max_body_bytes",
        "usage.db_path",
        "usage.poll",
        "window_gate.enabled",
    ]
    .into();

    let lines = lines_for(HALF_SET_FIXTURE);
    let tagged: Vec<(&str, &str)> = lines.iter().map(|l| path_and_source(l)).collect();

    let file: BTreeSet<&str> = tagged
        .iter()
        .filter(|(_, source)| *source == "file")
        .map(|(path, _)| *path)
        .collect();
    assert_eq!(file, expected_file, "file-tagged keys; lines:\n{lines:#?}");
    let default: BTreeSet<&str> = tagged
        .iter()
        .filter(|(_, source)| *source == "default")
        .map(|(path, _)| *path)
        .collect();
    assert_eq!(
        default, expected_default,
        "default-tagged keys; lines:\n{lines:#?}"
    );
    assert_eq!((file.len(), default.len()), (18, 11));
    assert_eq!(
        lines.len(),
        29,
        "every line is tagged file or default, once"
    );
}

#[test]
fn an_unset_code_default_key_prints_its_value_from_code() {
    let rows = [(
        "retry ceiling",
        "  retry.max_honored_retry_after_ms=3600000(default)",
    )];
    let lines = lines_for(HALF_SET_FIXTURE);
    for (name, expected) in rows {
        assert!(
            lines.iter().any(|l| l == expected),
            "row `{name}`: `{expected}` missing; lines:\n{lines:#?}"
        );
    }
}

#[test]
fn a_provider_kind_code_default_applies_only_to_entries_of_that_kind() {
    let raw = r#"
[providers.claude]
format = "anthropic-messages"
base_url = "https://api.anthropic.com"
credential = "env://K"
auth = "x-api-key"

[providers.codex]
format = "openai-responses"
base_url = "https://chatgpt.com/backend-api/codex"
credential = "env://K"
auth = "bearer"
"#;

    let lines = lines_for(raw);

    let pinned: Vec<&String> = lines
        .iter()
        .filter(|l| l.contains("codex_version"))
        .collect();
    assert_eq!(
        pinned,
        [&format!(
            "  providers.codex.codex_version=\"{}\"(default)",
            routectl_core::identity::codex::PINNED_CODEX_VERSION
        )],
        "lines:\n{lines:#?}"
    );
}

#[test]
fn a_credential_bearing_base_url_prints_only_its_origin() {
    let raw = r#"
[providers.relay]
format = "anthropic-messages"
base_url = "https://svc:sk-userinfo-FAKE@internal.example:8443/v1?key=sk-query-FAKE"
credential = "literal:sk-ant-FAKE-KEY"
auth = "x-api-key"
"#;

    let lines = lines_for(raw);
    let block = lines.join("\n");

    assert!(
        lines
            .iter()
            .any(|l| l == "  providers.relay.base_url=\"https://internal.example:8443\"(file)"),
        "the origin must still be shown; block:\n{block}"
    );
    for secret in [
        "sk-userinfo-FAKE",
        "sk-query-FAKE",
        "sk-ant-FAKE-KEY",
        "svc:",
        "?key=",
    ] {
        assert!(
            !block.contains(secret),
            "`{secret}` must not reach the settings block; block:\n{block}"
        );
    }
    // Another line prints a folder, whose name may hold the same text.
    for line in lines.iter().filter(|l| l.contains("base_url")) {
        assert!(!line.contains("/v1"), "the path must not be shown: {line}");
    }
}

#[test]
fn every_spelling_of_a_key_reads_file() {
    let rows = [
        ("section header", "[server]\nport = 9000\n"),
        ("dotted key", "server.port = 9000\n"),
        ("inline table", "server = { port = 9000 }\n"),
        (
            "nested dotted key in a section",
            "[retry]\nclasses.timeout = 1\n",
        ),
        (
            "nested inline table",
            "[retry]\nclasses = { timeout = 1 }\n",
        ),
    ];
    for (name, raw) in rows {
        let lines = lines_for(raw);
        let expected = if raw.contains("port") {
            "  server.port=9000(file)"
        } else {
            "  retry.classes.timeout=1(file)"
        };
        assert!(
            lines.iter().any(|l| l == expected),
            "row `{name}`: `{expected}` missing; lines:\n{lines:#?}"
        );
    }
}

#[test]
fn a_key_path_segment_that_is_not_a_bare_key_is_quoted() {
    let raw = "[aliases]\n\"claude-opus-*\" = \"fast\"\n";

    let lines = lines_for(raw);

    assert!(
        lines
            .iter()
            .any(|l| l == "  aliases.\"claude-opus-*\"=\"fast\"(file)"),
        "lines:\n{lines:#?}"
    );
}

/// Option keys resolved in the effective view's resolved tuning block.
const TUNING_BLOCK: &[&str] = &[
    "ModelEntry.stream_first_byte_timeout_ms",
    "PoolEntry.circuit_cooldown_ms",
    "PoolEntry.circuit_failures",
    "PoolEntry.request_timeout_ms",
    "PoolEntry.rpm_limit",
    "PoolEntry.stream_first_byte_timeout_ms",
    "ProviderEntry.circuit_cooldown_ms",
    "ProviderEntry.circuit_failures",
    "ProviderEntry.request_timeout_ms",
    "ProviderEntry.rpm_limit",
    "ProviderEntry.stream_first_byte_timeout_ms",
    "RetryPolicy.request_timeout_ms",
    "RetryPolicy.stream_first_byte_timeout_ms",
];

/// Option keys whose unset value means the feature is off, or that the
/// value is inherited from another table, kind rule or effective-view
/// section; each names what unset means.
const UNSET_MEANS_OFF_OR_INHERIT: &[(&str, &str)] = &[
    ("Config.mitm", "off: no MITM listener"),
    (
        "ModelEntry.context_window",
        "off: window unknown, model facts section",
    ),
    (
        "ModelEntry.history_reasoning",
        "inherit: the dialect's own rule",
    ),
    (
        "ModelEntry.max_output_tokens",
        "inherit: egress fill, model facts section",
    ),
    (
        "ModelEntry.pricing",
        "inherit: price tables, model facts section",
    ),
    (
        "ModelEntry.reasoning_dialect",
        "inherit: the egress dialect",
    ),
    ("PricingConfig.cache_read_per_mtok", "inherit: price tables"),
    (
        "PricingConfig.cache_write_1h_per_mtok",
        "inherit: price tables",
    ),
    (
        "PricingConfig.cache_write_5m_per_mtok",
        "inherit: price tables",
    ),
    (
        "PricingConfig.cache_write_per_mtok",
        "inherit: price tables, per lifetime",
    ),
    ("PricingConfig.input_per_mtok", "inherit: price tables"),
    ("PricingConfig.output_per_mtok", "inherit: price tables"),
    ("ProviderEntry.account_id_ref", "off: no ChatGPT account"),
    (
        "ProviderEntry.anthropic_version",
        "inherit: the pinned anthropic-version",
    ),
    ("ProviderEntry.base_url", "off: the entry rides its cloud"),
    ("ProviderEntry.cache_capability", "inherit: format rule"),
    ("ProviderEntry.cloak_mode", "inherit: auto"),
    (
        "ProviderEntry.cloak_strict_mode",
        "off: system content relocated",
    ),
    ("ProviderEntry.cloud", "off: the entry rides its base_url"),
    ("ProviderEntry.cloud_project_id", "off: project discovery"),
    ("ProviderEntry.context_management", "off: no emulation"),
    (
        "ProviderEntry.forward_client_headers",
        "off: no client header forwarded",
    ),
    ("ProviderEntry.reduction_enabled", "inherit: [reduction]"),
    ("ProviderEntry.user_agent", "inherit: the egress User-Agent"),
    ("ServerConfig.auth", "off: no listener auth"),
];

fn is_nullable(property: &Json) -> bool {
    let type_has_null = match property.get("type") {
        Some(Json::Array(types)) => types.iter().any(|t| t == "null"),
        _ => false,
    };
    let variant_is_null = ["anyOf", "oneOf"].iter().any(|k| {
        property.get(*k).and_then(Json::as_array).is_some_and(|vs| {
            vs.iter()
                .any(|v| v.get("type") == Some(&Json::from("null")))
        })
    });
    type_has_null || variant_is_null
}

/// Every nullable property of `object` and of each of its tagged variants,
/// as `<owner>.<field>`.
fn nullable_properties(owner: &str, object: &Json, out: &mut BTreeSet<String>) {
    if let Some(properties) = object.get("properties").and_then(Json::as_object) {
        for (field, property) in properties {
            if is_nullable(property) {
                out.insert(format!("{owner}.{field}"));
            }
        }
    }
    for key in ["oneOf", "anyOf", "allOf"] {
        for variant in object
            .get(key)
            .and_then(Json::as_array)
            .into_iter()
            .flatten()
        {
            nullable_properties(owner, variant, out);
        }
    }
}

fn schema_option_keys() -> BTreeSet<String> {
    let schema: Json = serde_json::from_str(&routectl_router::schema_gen::render_schema_json())
        .expect("schema is JSON");
    let mut keys = BTreeSet::new();
    nullable_properties("Config", &schema, &mut keys);
    let defs = schema
        .get("$defs")
        .and_then(Json::as_object)
        .expect("schema has $defs");
    for (name, def) in defs {
        nullable_properties(name, def, &mut keys);
    }
    keys
}

/// A code-default entry as the census names it: `<schema type>.<field>`.
fn census_key(default: &CodeDefault) -> String {
    let owner = match default.scope {
        DefaultScope::Section("retry") => "RetryPolicy",
        DefaultScope::ProviderFormat(_) => "ProviderEntry",
        DefaultScope::Section(other) => panic!("no schema type mapped for [{other}]"),
    };
    format!("{owner}.{}", default.key)
}

#[test]
fn every_option_key_in_the_config_schema_has_a_known_unset_meaning() {
    let schema_keys = schema_option_keys();
    let mut classified: Vec<&str> = TUNING_BLOCK.to_vec();
    classified.extend(UNSET_MEANS_OFF_OR_INHERIT.iter().map(|(key, _)| *key));
    let code_defaults: Vec<String> = CODE_DEFAULTS.iter().map(census_key).collect();
    classified.extend(code_defaults.iter().map(String::as_str));

    let mut seen = BTreeSet::new();
    let duplicated: Vec<&str> = classified
        .iter()
        .copied()
        .filter(|key| !seen.insert(*key))
        .collect();
    let unclassified: Vec<&String> = schema_keys
        .iter()
        .filter(|key| !seen.contains(key.as_str()))
        .collect();
    let stale: Vec<&&str> = seen
        .iter()
        .filter(|key| !schema_keys.contains(**key))
        .collect();

    assert!(
        unclassified.is_empty(),
        "Option keys with no entry: add each to the tuning block list, the code-default \
         table or the unset-means-off-or-inherit list: {unclassified:?}"
    );
    assert!(stale.is_empty(), "entries naming no schema key: {stale:?}");
    assert!(
        duplicated.is_empty(),
        "keys classified twice: {duplicated:?}"
    );
}

/// One credential-bearing field class: a fixture planting a distinct fake
/// secret, and the redacted line each surface must still print (key name
/// plus sentinel) so the absence is not vacuous.
struct SecretRow {
    name: &'static str,
    raw: &'static str,
    secrets: &'static [&'static str],
    settings_line: &'static str,
    show_line: &'static str,
}

const SECRET_ROWS: &[SecretRow] = &[
    SecretRow {
        name: "provider header_extras",
        raw: "[providers.gw]\nformat = \"openai-chat\"\nbase_url = \"https://gw.example\"\ncredential = \"env://K\"\nauth = \"bearer\"\n[providers.gw.header_extras]\n\
              cf-aig-authorization = \"Bearer sk-header-FAKE\"\n",
        secrets: &["sk-header-FAKE"],
        settings_line: "  providers.gw.header_extras.cf-aig-authorization=\"[REDACTED]\"(file)",
        show_line: "cf-aig-authorization = \"[REDACTED]\"",
    },
    SecretRow {
        name: "model header_extras",
        raw: "[models.m]\nprovider = \"gw\"\nupstream = \"u\"\n[models.m.header_extras]\n\
              helicone-auth = \"Bearer sk-modelheader-FAKE\"\n",
        secrets: &["sk-modelheader-FAKE"],
        settings_line: "  models.m.header_extras.helicone-auth=\"[REDACTED]\"(file)",
        show_line: "helicone-auth = \"[REDACTED]\"",
    },
    SecretRow {
        name: "provider payload_extras nested string",
        raw: "[providers.gw]\nformat = \"openai-chat\"\nbase_url = \"https://gw.example\"\ncredential = \"env://K\"\nauth = \"bearer\"\n[providers.gw.payload_extras.metadata]\n\
              api_token = \"sk-payload-FAKE\"\ntags = [\"sk-payload-array-FAKE\"]\n",
        secrets: &["sk-payload-FAKE", "sk-payload-array-FAKE"],
        settings_line: "  providers.gw.payload_extras.metadata.api_token=\"[REDACTED]\"(file)",
        show_line: "api_token = \"[REDACTED]\"",
    },
    SecretRow {
        name: "model payload_extras",
        raw: "[models.m]\nprovider = \"gw\"\nupstream = \"u\"\n[models.m.payload_extras]\n\
              user = \"sk-modelpayload-FAKE\"\n",
        secrets: &["sk-modelpayload-FAKE"],
        settings_line: "  models.m.payload_extras.user=\"[REDACTED]\"(file)",
        show_line: "user = \"[REDACTED]\"",
    },
    SecretRow {
        name: "cloud credential literal",
        raw: "[providers.mantle]\nformat = \"openai-chat\"\n\
              cloud = { name = \"aws\", region = \"us-west-2\" }\n\
              credential = \"literal:sk-mantle-FAKE\"\nauth = \"bearer\"\n",
        secrets: &["sk-mantle-FAKE"],
        settings_line: "  providers.mantle.credential=\"literal:[REDACTED]\"(file)",
        show_line: "credential = \"literal:[REDACTED]\"",
    },
    SecretRow {
        name: "server.auth.tokens literal",
        raw: "[server.auth]\ntokens = [\"literal:sk-listener-FAKE\", \"env://LISTENER\"]\n",
        secrets: &["sk-listener-FAKE"],
        settings_line: "  server.auth.tokens=[\"literal:[REDACTED]\", \"env://LISTENER\"](file)",
        show_line: "\"literal:[REDACTED]\",",
    },
    SecretRow {
        name: "bare credential",
        raw: "[providers.gw]\nformat = \"openai-chat\"\nbase_url = \"https://gw.example\"\n\
              credential = \"sk-bare-FAKE\"\nauth = \"bearer\"\n",
        secrets: &["sk-bare-FAKE"],
        settings_line: "  providers.gw.credential=\"[REDACTED]\"(file)",
        show_line: "credential = \"[REDACTED]\"",
    },
];

#[test]
fn no_credential_bearing_value_prints_from_show_or_the_settings_block() {
    for row in SECRET_ROWS {
        let config: Config = toml::from_str(row.raw).expect("fixture config parses");

        let block = lines_for(row.raw).join("\n");
        let shown = crate::commands::config::render_show(&config).expect("show renders");

        assert!(
            block.lines().any(|l| l == row.settings_line),
            "row `{}`: `{}` missing; block:\n{block}",
            row.name,
            row.settings_line
        );
        assert!(
            shown.lines().any(|l| l.trim() == row.show_line),
            "row `{}`: `{}` missing; shown:\n{shown}",
            row.name,
            row.show_line
        );
        for secret in row.secrets {
            assert!(
                !block.contains(secret),
                "row `{}`: `{secret}` reached the settings block:\n{block}",
                row.name
            );
            assert!(
                !shown.contains(secret),
                "row `{}`: `{secret}` reached `config show`:\n{shown}",
                row.name
            );
        }
    }
}
