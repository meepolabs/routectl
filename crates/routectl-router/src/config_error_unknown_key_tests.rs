//! Every fixed config table refuses a key it does not define, naming the key
//! and the table and no value; every open map accepts any name.

use serde_json::Value;

use super::{REJECTED_VALUE_TABLE, is_showable_key, parse_config};
use crate::class_policy::ConfigFailureClass;
use crate::config::Config;

/// A config with every fixed table and every open map present. A line
/// `#<path>` marks where a key of that table can be added.
const FULL: &str = r#"version = 5
#
[server]
port = 8787
#server
[server.auth]
tokens = ["env://TOKEN"]
#server.auth
[providers.p]
format = "anthropic-messages"
base_url = "https://api.anthropic.com"
credential = "env://KEY"
auth = "x-api-key"
#providers.p
[providers.p.cache_capability]
supports_top_level_cache_control = true
cache_hit_observable = false
#providers.p.cache_capability
[providers.p.header_extras]
#providers.p.header_extras
[providers.p.payload_extras]
#providers.p.payload_extras
[providers.b]
format = "bedrock-converse"
credential = "aws://chain"
auth = "aws-sigv4"
[providers.b.cloud]
name = "aws"
region = "us-east-1"
#providers.b.cloud
[pools.team]
members = ["p"]
#pools.team
[models.m]
provider = "p"
upstream = "u"
#models.m
[models.m.pricing]
input_per_mtok = 1.0
#models.m.pricing
[models.m.pricing.cache_write_per_mtok]
#models.m.pricing.cache_write_per_mtok
[models.m.header_extras]
#models.m.header_extras
[models.m.payload_extras]
#models.m.payload_extras
[aliases]
#aliases
[retry]
max_attempts = 3
#retry
[retry.classes]
server-error = 1
#retry.classes
[usage]
#usage
[cache]
#cache
[reduction]
#reduction
[capability]
#capability
[capability.overrides.p]
#capability.overrides.p
[window_gate]
#window_gate
[mitm]
#mitm
"#;

/// `retry.classes` is a map whose keys are the closed set of failure
/// classes, so it refuses an unknown name as a fixed table does.
const REFUSING_TABLES: &[&str] = &[
    "",
    "server",
    "server.auth",
    "providers.p",
    "providers.p.cache_capability",
    "providers.b.cloud",
    "pools.team",
    "models.m",
    "models.m.pricing",
    "retry",
    "retry.classes",
    "usage",
    "cache",
    "reduction",
    "capability",
    "capability.overrides.p",
    "window_gate",
    "mitm",
];

const SECRET: &str = "sk-live-PLANTED42";

fn with_line(table: &str, line: &str) -> String {
    let marker = format!("\n#{table}\n");
    assert_eq!(FULL.matches(&marker).count(), 1, "one marker for `{table}`");
    FULL.replace(&marker, &format!("\n{line}\n"))
}

fn unknown_key_line_of(err: &str) -> Option<&str> {
    err.lines().find(|line| line.starts_with("unknown key "))
}

#[test]
fn every_refusing_table_names_the_unknown_key_and_itself_and_no_value() {
    parse_config(FULL).expect("the control config parses");
    let values = [
        format!("\"{SECRET}\""),
        format!("{{ inner = \"{SECRET}\" }}"),
        format!("[\"{SECRET}\"]"),
    ];

    for table in REFUSING_TABLES {
        for value in &values {
            let text = with_line(table, &format!("max_atempts = {value}"));

            let err = parse_config(&text).expect_err(table);

            let expected = if table.is_empty() {
                "unknown key `max_atempts` at the top level".to_string()
            } else {
                format!("unknown key `max_atempts` in `[{table}]`")
            };
            assert_eq!(unknown_key_line_of(&err), Some(expected.as_str()), "{err}");
        }
    }
}

#[test]
fn every_open_map_accepts_a_name_the_schema_does_not_define() {
    let additions = [
        ("providers.p.header_extras", "x-any = \"v\""),
        ("providers.p.payload_extras", "any = { nested = [1] }"),
        ("models.m.header_extras", "x-any = \"v\""),
        ("models.m.payload_extras", "any = { nested = [1] }"),
        ("models.m.pricing.cache_write_per_mtok", "\"30m\" = 1.0"),
        ("aliases", "any = \"m\""),
        ("mitm", "[capability.overrides.any]"),
        ("mitm", "[pools.any]\nmembers = [\"p\"]"),
        ("mitm", "[models.any]\nprovider = \"p\"\nupstream = \"u\""),
        (
            "mitm",
            "[providers.any]\nformat = \"openai-chat\"\nbase_url = \"http://127.0.0.1:1\"\n\
             credential = \"env://KEY\"\nauth = \"bearer\"",
        ),
    ];

    for (table, line) in additions {
        let parsed = parse_config(&with_line(table, line));

        assert!(parsed.is_ok(), "{table} + {line}: {parsed:?}");
    }
}

/// The derived schema marks a table that refuses unknown keys with
/// `additionalProperties: false`, so a table added without it fails here.
#[test]
fn every_table_type_of_the_schema_refuses_unknown_keys() {
    fn collect<'v>(node: &'v Value, at: &str, tables: &mut Vec<(String, &'v Value)>) {
        match node {
            Value::Object(map) => {
                if map.get("properties").is_some_and(Value::is_object) && map.contains_key("type") {
                    tables.push((at.to_string(), node));
                }
                for (key, child) in map {
                    collect(child, &format!("{at}/{key}"), tables);
                }
            }
            Value::Array(items) => {
                for (index, child) in items.iter().enumerate() {
                    collect(child, &format!("{at}/{index}"), tables);
                }
            }
            _ => {}
        }
    }
    let schema = serde_json::to_value(schemars::schema_for!(Config)).expect("schema serializes");
    let mut tables = Vec::new();

    collect(&schema, "", &mut tables);

    // `retry.classes` is a map in the schema; every other row is a type.
    assert_eq!(tables.len(), REFUSING_TABLES.len() - 1, "{tables:#?}");
    let open: Vec<&String> = tables
        .iter()
        .filter(|(_, table)| table.get("additionalProperties") != Some(&Value::Bool(false)))
        .map(|(at, _)| at)
        .collect();
    assert!(open.is_empty(), "tables that ignore unknown keys: {open:?}");
}

#[test]
fn a_key_not_shaped_like_a_schema_key_is_withheld() {
    let longest = "a".repeat(40);
    let too_long = "a".repeat(41);
    let withheld = [
        ("mixed case and digits", "sk-live-ABC_123"),
        ("hex token", "deadbeef0123456789abcdef"),
        ("quoted reference", "\"literal:sk.live\""),
        ("backtick", "\"a`b\""),
        ("hyphen", "max-atempts"),
        ("capital", "Max_atempts"),
        ("non-ascii", "\"cl\u{e9}\""),
        ("empty", "\"\""),
        ("over the length limit", too_long.as_str()),
    ];

    let shown = parse_config(&format!("[retry]\n{longest} = 1\n")).expect_err("refused");
    assert_eq!(
        unknown_key_line_of(&shown),
        Some(format!("unknown key `{longest}` in `[retry]`").as_str())
    );
    for (label, key) in withheld {
        for (table, place) in [("", "at the top level"), ("[retry]\n", "in `[retry]`")] {
            let err = parse_config(&format!("{table}{key} = 1\n")).expect_err(label);

            let expected = format!("unknown key (name withheld) {place}");
            assert_eq!(
                unknown_key_line_of(&err),
                Some(expected.as_str()),
                "{label}"
            );
        }
    }
}

#[test]
fn a_table_header_that_is_the_unknown_key_follows_the_key_rule() {
    let cases = [
        ("[retri]\na = 1\n", "unknown key `retri` at the top level"),
        (
            "[sk-live-ABC_123]\na = 1\n",
            "unknown key (name withheld) at the top level",
        ),
        (
            "[server.sk-live-ABC_123]\na = 1\n",
            "unknown key (name withheld) in `[server]`",
        ),
    ];

    for (text, expected) in cases {
        let err = parse_config(text).expect_err(expected);

        assert_eq!(unknown_key_line_of(&err), Some(expected), "{err}");
    }
}

#[test]
fn an_entry_name_in_the_table_path_follows_the_bare_key_rule() {
    let cases = [
        ("team-1", "unknown key `bogus` in `[pools.team-1]`"),
        (
            "\"sk.live PLANTED\"",
            "unknown key `bogus` in `[pools.<quoted name>]`",
        ),
    ];

    for (name, expected) in cases {
        let err = parse_config(&format!("[pools.{name}]\nmembers = []\nbogus = 1\n"))
            .expect_err(expected);

        assert_eq!(unknown_key_line_of(&err), Some(expected), "{err}");
    }
}

#[test]
fn an_unknown_value_is_not_reported_as_a_key() {
    let entry = |format: &str, cloud: &str| {
        format!(
            "[providers.b]\nformat = \"{format}\"\ncloud = {{ {cloud} }}\n\
             credential = \"aws://chain\"\nauth = \"aws-sigv4\"\n"
        )
    };
    let cases = [
        entry(SECRET, "name = \"aws\", region = \"r\""),
        entry("bedrock-converse", "name = \"region\", region = \"r\""),
        format!("[server]\nport = \"{SECRET}\"\n"),
    ];

    for text in cases {
        let err = parse_config(&text).expect_err(&text);

        assert_eq!(unknown_key_line_of(&err), None, "{err}");
    }
}

/// Every string `schema` holds under `const` or in an `enum` list.
fn constants(schema: &Value) -> Vec<String> {
    match schema {
        Value::Object(map) => map
            .iter()
            .flat_map(|(key, child)| match (key.as_str(), child) {
                ("const", Value::String(name)) => vec![name.clone()],
                ("enum", Value::Array(names)) => names
                    .iter()
                    .filter_map(|name| name.as_str().map(str::to_string))
                    .collect(),
                _ => constants(child),
            })
            .collect(),
        Value::Array(items) => items.iter().flat_map(constants).collect(),
        _ => Vec::new(),
    }
}

/// Every property name of every table `schema` describes.
fn property_names(schema: &Value) -> Vec<String> {
    let mut names = Vec::new();
    match schema {
        Value::Object(map) => {
            if let Some(Value::Object(properties)) = map.get("properties") {
                names.extend(properties.keys().cloned());
            }
            names.extend(map.values().flat_map(property_names));
        }
        Value::Array(items) => names.extend(items.iter().flat_map(property_names)),
        _ => {}
    }
    names
}

fn fixed_names() -> Vec<String> {
    let config = serde_json::to_value(schemars::schema_for!(Config)).expect("schema serializes");
    let classes =
        serde_json::to_value(schemars::schema_for!(ConfigFailureClass)).expect("schema serializes");
    let fields = property_names(&config);
    let classes = constants(&classes);
    assert!(fields.contains(&"cache_write_5m_per_mtok".to_string()));
    assert!(classes.contains(&"server-error".to_string()));
    fields.into_iter().chain(classes).collect()
}

#[test]
fn every_fixed_name_of_the_config_is_showable() {
    let withheld: Vec<String> = fixed_names()
        .into_iter()
        .filter(|name| !is_showable_key(name))
        .collect();

    assert!(withheld.is_empty(), "{withheld:?}");
}

/// The shape alone passes a lower-case word, so only the names it refuses
/// show that a fixed name is matched whole and as written.
#[test]
fn a_name_that_only_resembles_a_fixed_one_is_withheld() {
    let outside_the_shape: Vec<String> = fixed_names()
        .into_iter()
        .filter(|name| name.contains(|c: char| c != '_' && !c.is_ascii_lowercase()))
        .collect();
    assert!(!outside_the_shape.is_empty());

    for name in outside_the_shape {
        let near = [
            format!("{name}x"),
            format!("x{name}"),
            format!("{name} "),
            name[..name.len() - 1].to_string(),
            name.to_uppercase(),
        ];
        for key in near {
            assert!(!is_showable_key(&key), "`{key}`");
        }
    }
}

#[test]
fn a_fixed_name_in_the_wrong_table_is_named() {
    for name in ["cache_write_5m_per_mtok", "server-error"] {
        let err = parse_config(&format!("[retry]\n{name} = 1\n")).expect_err(name);

        let expected = format!("unknown key `{name}` in `[retry]`");
        assert_eq!(unknown_key_line_of(&err), Some(expected.as_str()), "{err}");
    }
}

/// The table is the leading part of the parser's own path that the schema
/// fixes, so every spelling of a place answers alike and an entry name ends it.
#[test]
fn a_rejected_value_names_only_the_fixed_part_of_its_table() {
    let rows = [
        ("header", "[aliases]\nsk-FAKE1 = 5\n", Some("aliases")),
        (
            "quoted header",
            "[\"aliases\"]\nsk-FAKE1 = 5\n",
            Some("aliases"),
        ),
        (
            "spaced header",
            "[ retry . classes ]\nserver-error = \"x\"\n",
            Some("retry.classes"),
        ),
        (
            "entry header",
            "[models.sk-FAKE1]\ncontext_window = \"x\"\n",
            Some("models"),
        ),
        (
            "quoted entry header",
            "[models.\"sk.FAKE1\"]\ncontext_window = \"x\"\n",
            Some("models"),
        ),
        (
            "entry named as a field",
            "[models.pricing]\ncontext_window = \"x\"\n",
            Some("models"),
        ),
        (
            "table below an entry",
            "[models.sk-FAKE1.pricing]\ninput_per_mtok = \"x\"\n",
            Some("models"),
        ),
        (
            "dotted key",
            "[models]\nsk-FAKE1.context_window = \"x\"\n",
            Some("models"),
        ),
        (
            "dotted key before a header",
            "models.sk-FAKE1.context_window = \"x\"\n",
            Some("models"),
        ),
        (
            "quoted name with a dot",
            "[aliases]\n\"retry.sk-FAKE1\" = 5\n",
            Some("aliases"),
        ),
        (
            "inline table",
            "[models]\nsk-FAKE1 = { context_window = \"x\" }\n",
            Some("models"),
        ),
        (
            "inline table before a header",
            "aliases = { sk-FAKE1 = 5 }\n",
            Some("aliases"),
        ),
        (
            "array",
            "[server.auth]\ntokens = [\n  5,\n]\n",
            Some("server.auth"),
        ),
        (
            "array of tables",
            "[[models.sk-FAKE1]]\nprovider = \"p\"\n",
            Some("models"),
        ),
        (
            "array of tables at the top",
            "[[aliases]]\nsk-FAKE1 = 5\n",
            None,
        ),
        ("before the first header", "server = 5\n", None),
        ("unknown key", "sk-FAKE1 = 5\n", None),
        (
            "unknown value",
            "[models.m]\nhistory_reasoning = \"x\"\n",
            None,
        ),
        ("syntax", "[aliases]\nsk-FAKE1 = = 5\n", None),
    ];

    for (row, text, table) in rows {
        let err = parse_config(text).expect_err(row);

        let line = err.lines().find(|l| l.starts_with(REJECTED_VALUE_TABLE));
        let expected = table.map(|table| format!("{REJECTED_VALUE_TABLE}`{table}`"));
        assert_eq!(line, expected.as_deref(), "{row}: {err}");
    }
}

#[test]
fn a_rejected_value_of_every_choice_field_names_its_table() {
    let rows = [
        ("providers", "format"),
        ("providers", "auth"),
        ("providers", "cloak_mode"),
        ("pools", "seat_selection"),
        ("models", "reasoning_dialect"),
        ("models", "history_reasoning"),
    ];

    for (table, field) in rows {
        let err = parse_config(&format!("[{table}.sk-FAKE1]\n{field} = 5\n")).expect_err(field);

        let expected = format!("{REJECTED_VALUE_TABLE}`{table}`");
        assert_eq!(
            err.lines().last(),
            Some(expected.as_str()),
            "{field}: {err}"
        );
    }
}
