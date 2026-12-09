//! Every config table published in the operator-facing docs must parse as
//! the schema type it names, and every published WHOLE config must also
//! survive the semantic validators an operator's `config check` runs.
//!
//! `Config` and `ProviderEntry` are `deny_unknown_fields`, so a key written
//! on a table that has none -- a `[models.X]` knob copied onto a provider
//! entry, a retired provider key left behind, a renamed field -- is a parse
//! error. Parsing is not enough on its own though: a config can
//! deserialize perfectly and still be unloadable (an alias whose key equals
//! the nickname it points at is a one-hop cycle the loader refuses), so a
//! block carrying a `version` key -- i.e. one an operator can save as their
//! whole `config.toml` -- additionally runs the version preflight and the
//! `config check` validator suite.
//!
//! Without this test both classes surface at an operator's next startup,
//! after they copied the block out of the docs; with it, the docs and the
//! schema drift apart at commit time instead.
//!
//! Sources: `docs/CONFIGURATION.md`, `docs/PROVIDER-QUIRKS.md`,
//! `docs/REMOTE-CONTROL.md` and every page in [`DOC_PAGES`], the README
//! among them (every fenced ```toml block), plus `examples/config.toml`
//! (whole file). All are `include_str!`d, so moving or renaming any of
//! them is a compile error rather than a silently skipped check.

use std::collections::BTreeMap;

use routectl_cli::commands::config::validation_report;
use routectl_router::{
    Config, collect_config_validation, preflight_config_version, retired_key_message,
};

const CONFIGURATION_MD: &str = include_str!("../../../docs/CONFIGURATION.md");
const README_MD: &str = include_str!("../../../README.md");
const PROVIDER_QUIRKS_MD: &str = include_str!("../../../docs/PROVIDER-QUIRKS.md");
const REMOTE_CONTROL_MD: &str = include_str!("../../../docs/REMOTE-CONTROL.md");
const EXAMPLE_CONFIG: &str = include_str!("../../../examples/config.toml");
const SETUP_API_KEY_MD: &str = include_str!("../../../docs/SETUP-API-KEY.md");
const SETUP_SUBSCRIPTION_MD: &str = include_str!("../../../docs/SETUP-SUBSCRIPTION.md");
const SETUP_POOL_MD: &str = include_str!("../../../docs/SETUP-POOL.md");
const SETUP_BEDROCK_MD: &str = include_str!("../../../docs/SETUP-BEDROCK.md");
const USE_ANOTHER_MODEL_MD: &str = include_str!("../../../docs/USE-ANOTHER-MODEL.md");
const SETUP_FALLBACK_MD: &str = include_str!("../../../docs/SETUP-FALLBACK.md");
const USAGE_AND_COST_MD: &str = include_str!("../../../docs/USAGE-AND-COST.md");
const UPDATE_AND_UNINSTALL_MD: &str = include_str!("../../../docs/UPDATE-AND-UNINSTALL.md");

/// One documentation page held to the config-block bar, with the least it
/// must yield so a scanner or classifier regression cannot leave it
/// vacuously green.
struct DocPage {
    /// Repo-relative path; every failure message names it.
    label: &'static str,
    source: &'static str,
    min_blocks: usize,
    min_whole_configs: usize,
}

const DOC_PAGES: &[DocPage] = &[
    // The landing page carries no config block; it stays scanned so one
    // added later is held to the same bar.
    DocPage {
        label: "README.md",
        source: README_MD,
        min_blocks: 0,
        min_whole_configs: 0,
    },
    DocPage {
        label: "docs/SETUP-API-KEY.md",
        source: SETUP_API_KEY_MD,
        min_blocks: 2,
        min_whole_configs: 1,
    },
    DocPage {
        label: "docs/SETUP-SUBSCRIPTION.md",
        source: SETUP_SUBSCRIPTION_MD,
        min_blocks: 3,
        min_whole_configs: 1,
    },
    DocPage {
        label: "docs/SETUP-POOL.md",
        source: SETUP_POOL_MD,
        min_blocks: 1,
        min_whole_configs: 1,
    },
    DocPage {
        label: "docs/SETUP-BEDROCK.md",
        source: SETUP_BEDROCK_MD,
        min_blocks: 2,
        min_whole_configs: 1,
    },
    DocPage {
        label: "docs/USE-ANOTHER-MODEL.md",
        source: USE_ANOTHER_MODEL_MD,
        min_blocks: 3,
        min_whole_configs: 2,
    },
    DocPage {
        label: "docs/SETUP-FALLBACK.md",
        source: SETUP_FALLBACK_MD,
        min_blocks: 2,
        min_whole_configs: 1,
    },
    DocPage {
        label: "docs/USAGE-AND-COST.md",
        source: USAGE_AND_COST_MD,
        min_blocks: 1,
        min_whole_configs: 0,
    },
    // Carries no config block today; scanned so one added later is held
    // to the same bar.
    DocPage {
        label: "docs/UPDATE-AND-UNINSTALL.md",
        source: UPDATE_AND_UNINSTALL_MD,
        min_blocks: 0,
        min_whole_configs: 0,
    },
];

/// Top-level `Config` tables that are MAPS of typed entries, paired with
/// the keys an entry must carry to be a whole entry rather than a
/// documentation fragment. An empty list means any non-empty table counts.
const ENTRY_SECTIONS: &[(&str, &[&str])] = &[
    ("providers", &["format"]),
    ("pools", &["members"]),
    ("models", &["provider", "upstream"]),
];

/// Fenced ```toml blocks as `(1-based opening-fence line, body)` pairs, in
/// document order and without their fences.
fn toml_blocks(markdown: &str) -> Vec<(usize, String)> {
    let mut blocks = Vec::new();
    let mut body: Option<(usize, Vec<&str>)> = None;

    for (index, line) in markdown.lines().enumerate() {
        match (&mut body, line.trim_end()) {
            (None, "```toml") => body = Some((index + 1, Vec::new())),
            (Some(_), "```") => {
                let (fence_line, lines) = body.take().expect("open block");
                blocks.push((fence_line, lines.join("\n")));
            }
            (Some((_, lines)), _) => lines.push(line),
            (None, _) => {}
        }
    }
    blocks
}

/// What one fenced block is worth checking for.
struct BlockShape {
    /// Schema-typed things the block populates: one per complete entry in
    /// an [`ENTRY_SECTIONS`] map plus one per populated singleton section
    /// (`[server]`, `[retry]`, `[bedrock]`, `[log]`, ...).
    units: usize,
    /// The block sketches a shape rather than configuring anything: it
    /// carries a placeholder that cannot deserialize (see the skip rule on
    /// [`classify`]).
    fragment: bool,
    /// The block carries a `version` key, so an operator can save it as a
    /// whole `config.toml` -- it is held to the loader's semantic bar too.
    whole_config: bool,
}

/// The `format` string each complete `[providers.<name>]` table declares.
fn declared_formats(table: &toml::Table) -> BTreeMap<String, String> {
    let Some(toml::Value::Table(providers)) = table.get("providers") else {
        return BTreeMap::new();
    };
    providers
        .iter()
        .filter_map(|(name, entry)| {
            let format = entry.as_table()?.get("format")?.as_str()?;
            Some((name.clone(), format.to_string()))
        })
        .collect()
}

/// Classify one block: how much of the schema it populates, and whether it
/// is a fragment to skip.
///
/// SKIP RULE (deliberate, do not "fix" this into flagging fragments): the
/// docs also publish FRAGMENTS, and a fragment cannot deserialize as a
/// `Config` because the placeholder tables it contains are missing their
/// required fields. Two shapes occur -- a lone sub-table such as
/// `[providers.anthropic-default.header_extras]` (a provider entry with no
/// `format`), and the top-level shape sketch whose `[providers.X]`,
/// `[models.X]` and `[server.auth]` placeholders
/// carry no keys at all. Both are detected the same way: an entry in an
/// [`ENTRY_SECTIONS`] map that lacks its required keys, or a singleton
/// section that is an empty table, marks the whole block a fragment. The
/// block is checked only when every table it opens is populated.
fn classify(table: &toml::Table) -> BlockShape {
    let mut units = 0usize;
    let mut fragment = false;

    for (key, value) in table {
        if key == "version" {
            continue;
        }
        match ENTRY_SECTIONS.iter().find(|(name, _)| name == key) {
            Some((_, required)) => {
                let Some(entries) = value.as_table() else {
                    fragment = true;
                    continue;
                };
                for entry in entries.values() {
                    let complete = entry.as_table().is_some_and(|entry| {
                        if required.is_empty() {
                            !entry.is_empty()
                        } else {
                            required.iter().all(|key| entry.contains_key(*key))
                        }
                    });
                    if complete {
                        units += 1;
                    } else {
                        fragment = true;
                    }
                }
            }
            None => match value.as_table() {
                Some(section) if section.is_empty() => fragment = true,
                _ => units += 1,
            },
        }
    }

    BlockShape {
        units,
        fragment,
        whole_config: table.contains_key("version"),
    }
}

/// One block's contribution to a source file's coverage totals.
#[derive(Default)]
struct Checked {
    blocks: usize,
    units: usize,
    whole_configs: usize,
}

impl Checked {
    const fn add(&mut self, shape: &BlockShape) {
        self.blocks += 1;
        self.units += shape.units;
        if shape.whole_config {
            self.whole_configs += 1;
        }
    }
}

/// Scan every fenced ```toml block in one markdown source, asserting each
/// against the schema, and total up what was actually checkable.
fn check_markdown_source(label: &str, markdown: &str) -> Checked {
    let mut checked = Checked::default();
    for (line, body) in toml_blocks(markdown) {
        let origin = format!("{label} fenced toml block at line {line}");
        if let Some(shape) = assert_block_matches_schema(&origin, &body) {
            checked.add(&shape);
        }
    }
    checked
}

/// Assert `toml_src` deserializes into the schema types it names -- and,
/// when it is a whole config, that it also loads. `origin` identifies the
/// block in every failure message.
fn assert_block_matches_schema(origin: &str, toml_src: &str) -> Option<BlockShape> {
    // Every fenced ```toml block is TOML, including the ones this harness
    // then skips as fragments: a block that does not even parse as TOML is
    // a doc bug regardless of which tables it opens.
    let table: toml::Table = toml_src
        .parse()
        .unwrap_or_else(|e| panic!("{origin} must be valid TOML: {e}\n---\n{toml_src}\n---"));

    assert_no_retired_keys(origin, &table);

    let shape = classify(&table);
    if shape.units == 0 || shape.fragment {
        return None;
    }

    let cfg: Config = toml::from_str(toml_src)
        .unwrap_or_else(|e| panic!("{origin} must parse as a config: {e}\n---\n{toml_src}\n---"));

    for (name, format) in &declared_formats(&table) {
        let entry = cfg
            .providers
            .get(name)
            .unwrap_or_else(|| panic!("{origin} must define provider `{name}`"));
        assert_eq!(
            entry.format().as_str(),
            format,
            "{origin}: provider `{name}` declares format `{format}` but parsed as \
             `{}`",
            entry.format().as_str()
        );
    }

    if shape.whole_config {
        assert_whole_config_loads(origin, toml_src, &cfg);
    } else {
        assert_provider_entries_validate(origin, &cfg);
    }

    Some(shape)
}

/// A recipe block is merged into an operator's config rather than saved
/// whole, so its models may name providers it does not carry. Its provider
/// entries still have to load on their own: the provider plan (credential
/// scheme, carrier, format x auth, managed-login containment) and the
/// per-entry validators run over a config holding only those entries.
fn assert_provider_entries_validate(origin: &str, cfg: &Config) {
    if cfg.providers.is_empty() {
        return;
    }
    let providers_only = Config {
        providers: cfg.providers.clone(),
        ..Config::default()
    };
    let validation = collect_config_validation(&providers_only);
    assert!(
        validation.errors.is_empty(),
        "{origin} publishes provider entries that fail validation:\n  - {}",
        validation.errors.join("\n  - "),
    );
}

/// Every dotted key path `table` sets, tables walked recursively.
fn dotted_key_paths(prefix: &str, table: &toml::Table, out: &mut Vec<String>) {
    for (key, value) in table {
        let path = if prefix.is_empty() {
            key.clone()
        } else {
            format!("{prefix}.{key}")
        };
        if let toml::Value::Table(inner) = value {
            dotted_key_paths(&path, inner, out);
        }
        out.push(path);
    }
}

/// No block may publish a retired key, fragments included: an entry written
/// in a retired shape lacks the keys that make it a whole entry, so the
/// skip rule on [`classify`] would otherwise pass it over unchecked.
fn assert_no_retired_keys(origin: &str, table: &toml::Table) {
    let mut paths = Vec::new();
    dotted_key_paths("", table, &mut paths);
    let retired: Vec<String> = paths
        .iter()
        .filter_map(|path| retired_key_message(path))
        .collect();
    assert!(
        retired.is_empty(),
        "{origin} publishes retired keys:\n  - {}",
        retired.join("\n  - "),
    );
}

/// The semantic half, for a block an operator can save verbatim as their
/// `config.toml`: the version preflight the loader runs off the raw text,
/// then the `config check` validator suite (alias cycles and patterns,
/// model-to-provider references, pool membership, float and base-URL
/// sanity, the Bedrock model-family, credential and region checks). Secret
/// RESOLUTION is deliberately not exercised -- every published credential is
/// a reference to an env var or a login the test machine does not have, and
/// an unresolved ref is a warning rather than an error even for an operator.
fn assert_whole_config_loads(origin: &str, toml_src: &str, cfg: &Config) {
    if let Err(e) = preflight_config_version(toml_src) {
        panic!("{origin} is a whole config that the version preflight rejects: {e}");
    }

    let report = validation_report(cfg, Some(toml_src));
    assert!(
        report.errors.is_empty(),
        "{origin} is a whole config an operator can save, but it fails validation:\n  - {}",
        report.errors.join("\n  - "),
    );
}

#[test]
fn documented_config_blocks_parse_and_whole_configs_validate() {
    let checked = check_markdown_source("docs/CONFIGURATION.md", CONFIGURATION_MD);

    // A refactor that breaks the fence scanner or the block classifier
    // would otherwise leave this test vacuously green over zero blocks.
    // Floors equal today's counts (50 blocks, 76 units, 1 whole config):
    // the scanner only sees column-0 fences, so a block indented under a
    // list item silently drops out and must trip the floor. An edit that
    // removes a block on purpose lowers the floor in the same change.
    assert!(
        checked.blocks >= 50,
        "expected the docs to carry many config blocks, checked only {}",
        checked.blocks
    );
    assert!(
        checked.units >= 76,
        "expected the docs to populate many config tables, checked only {}",
        checked.units
    );
    assert!(
        checked.whole_configs >= 1,
        "expected the docs to publish at least one whole config"
    );
}

#[test]
fn the_example_config_parses_and_validates() {
    let shape = assert_block_matches_schema("examples/config.toml", EXAMPLE_CONFIG)
        .expect("examples/config.toml is a whole config, never a fragment");
    assert!(
        shape.units >= 15,
        "expected many populated tables in examples/config.toml, found {}",
        shape.units
    );
    assert!(
        shape.whole_config,
        "examples/config.toml must carry a `version` key"
    );
}

/// The provider-quirks recipes are the blocks an operator copies when a
/// specific upstream misbehaves -- per-model knobs, auth selectors, header
/// and payload extras, timeout bumps. Every one of them names a concrete
/// provider format, so a knob written on the wrong table is exactly the class
/// this harness catches. None carries a `version` key: they are recipes to
/// merge into a config, not configs to save, so there is no whole-config
/// floor here.
#[test]
fn provider_quirks_config_blocks_parse() {
    let checked = check_markdown_source("docs/PROVIDER-QUIRKS.md", PROVIDER_QUIRKS_MD);

    // 12 of the 14 fenced blocks are checkable today (25 units); the other
    // two are the "...the fields above, plus:" provider snippets the skip
    // rule on `classify` covers. Floors sit below today's counts so
    // ordinary recipe edits do not trip them.
    assert!(
        checked.blocks >= 12,
        "expected the quirks recipes to carry many config blocks, checked only {}",
        checked.blocks
    );
    assert!(
        checked.units >= 24,
        "expected the quirks recipes to populate many config tables, checked only {}",
        checked.units
    );
}

/// The remote-control doc publishes the `[mitm]` front-proxy block and the
/// forwarded-credential provider entry -- both schema-typed, and the
/// `[mitm]` one carries a removed-field preflight, so a stale key here is
/// a config an operator cannot load.
#[test]
fn remote_control_config_blocks_parse() {
    let checked = check_markdown_source("docs/REMOTE-CONTROL.md", REMOTE_CONTROL_MD);

    // Two of the three fenced blocks are checkable; the third is the bare
    // `[mitm]` header shown for its defaults, an empty singleton section
    // the skip rule treats as a fragment.
    assert!(
        checked.blocks >= 2,
        "expected the remote-control doc to carry its config blocks, checked only {}",
        checked.blocks
    );
    assert!(
        checked.units >= 2,
        "expected the remote-control doc to populate its config tables, checked only {}",
        checked.units
    );
}

/// The how-to pages are where a newcomer copies a config from on their
/// first run, so a block there that does not load is a broken first run.
/// Every page in [`DOC_PAGES`] gets the same checks as the reference docs,
/// and must yield at least its floors of checkable blocks and whole
/// configs. To cover another page, add one `include_str!` const and one
/// row.
#[test]
fn doc_page_config_blocks_parse_and_whole_configs_validate() {
    for page in DOC_PAGES {
        let checked = check_markdown_source(page.label, page.source);

        assert!(
            checked.blocks >= page.min_blocks,
            "{}: expected at least {} checkable config blocks, checked {}",
            page.label,
            page.min_blocks,
            checked.blocks
        );
        assert!(
            checked.whole_configs >= page.min_whole_configs,
            "{}: expected at least {} whole configs, checked {}",
            page.label,
            page.min_whole_configs,
            checked.whole_configs
        );
    }
}
