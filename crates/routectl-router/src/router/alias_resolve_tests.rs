//! The config-only resolver against the router's own dispatch: for every
//! precedence step, the chain read off the config matches the chain
//! `dispatch_chain` builds from the installed model table.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use async_trait::async_trait;
use futures::stream::BoxStream;
use routectl_core::{ChatChunk, ChatRequest, ChatResponse, Error, Provider, Result};

use super::*;
use crate::config::ModelEntry;
use crate::resolved::ResolvedModel;
use crate::router::ALIAS_MAX_RECURSION_DEPTH;
use crate::router::Router;

struct InertProvider;

#[async_trait]
impl Provider for InertProvider {
    fn id(&self) -> &'static str {
        "inert"
    }
    fn normalize_request(&self, _: &ChatRequest) -> Result<serde_json::Value> {
        Ok(serde_json::json!({}))
    }
    fn normalize_response(&self, _: serde_json::Value) -> Result<ChatResponse> {
        Err(Error::normalize_response("inert", "unused"))
    }
    async fn complete(&self, _: ChatRequest) -> Result<ChatResponse> {
        Err(Error::normalize_response("inert", "unused"))
    }
    async fn stream(&self, _: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        Err(Error::normalize_response("inert", "unused"))
    }
}

fn single(target: &str) -> AliasValue {
    AliasValue::Single(target.to_string())
}

fn chain(targets: &[&str]) -> AliasValue {
    AliasValue::Chain(targets.iter().map(|t| (*t).to_string()).collect())
}

fn config_with(models: &[&str], aliases: &[(&str, AliasValue)]) -> Config {
    let mut config = Config::default();
    for nickname in models {
        config.models.insert(
            (*nickname).to_string(),
            ModelEntry::new(format!("p-{nickname}"), format!("u-{nickname}")),
        );
    }
    for (key, value) in aliases {
        config.aliases.insert((*key).to_string(), value.clone());
    }
    config
}

/// A router whose installed model table holds every `[models]` nickname
/// of `config`, so dispatch and the config-only resolver see one world.
fn router_for(config: &Config) -> Router {
    let mut router = Router::new(Arc::new(config.clone()));
    let mut resolved: BTreeMap<String, Arc<ResolvedModel>> = BTreeMap::new();
    for (nickname, entry) in &config.models {
        let provider: Arc<dyn Provider> = Arc::new(InertProvider);
        resolved.insert(
            nickname.clone(),
            Arc::new(ResolvedModel::new(
                nickname.clone(),
                entry.provider.clone(),
                provider,
                entry.upstream.clone(),
            )),
        );
    }
    router.install_resolved_models(resolved);
    router
}

fn dispatched_nicknames(router: &Router, wire: &str) -> Vec<String> {
    router
        .dispatch_chain(wire, None)
        .expect("dispatch_chain resolves the wire name")
        .into_iter()
        .map(|target| target.nickname.expect("a direct target names its model"))
        .collect()
}

fn resolved_nicknames(config: &Config, wire: &str) -> Vec<String> {
    let value = resolve_alias_value(config, wire).expect("the wire name resolves");
    alias_steps(config, &value)
        .expect("the chain is within the depth bound")
        .into_iter()
        .flat_map(|step| step.models)
        .collect()
}

fn precedence_config() -> Config {
    config_with(
        &[
            "m-a",
            "m-b",
            "m-c",
            "shadowed",
            "claude-x-direct",
            "glob-shadowed-1",
        ],
        &[
            ("fast", chain(&["m-b", "m-a"])),
            ("claude-*", single("m-a")),
            ("claude-x-*", chain(&["m-b", "m-c"])),
            ("shadowed", chain(&["m-c", "m-a"])),
            ("glob-shadowed-*", single("m-b")),
            ("bad*glob-*", single("m-a")),
            ("mod\u{e8}le-*", chain(&["m-c", "m-a"])),
            ("default", chain(&["m-c", "m-b"])),
        ],
    )
}

#[test]
fn resolve_alias_value_picks_the_chain_dispatch_chain_dispatches() {
    // Arrange
    let config = precedence_config();
    let router = router_for(&config);
    let rows: [(&str, &str, &[&str]); 9] = [
        ("exact key", "fast", &["m-b", "m-a"]),
        ("shorter of two globs", "claude-y", &["m-a"]),
        ("longest of two globs", "claude-x-9", &["m-b", "m-c"]),
        ("direct nickname", "m-c", &["m-c"]),
        ("alias shadows a nickname", "shadowed", &["m-c", "m-a"]),
        ("glob shadows a nickname", "glob-shadowed-1", &["m-b"]),
        ("default only", "no-such-wire", &["m-c", "m-b"]),
        (
            "invalid glob key never matches",
            "bad*glob-1",
            &["m-c", "m-b"],
        ),
        ("non-ASCII glob prefix", "mod\u{e8}le-1", &["m-c", "m-a"]),
    ];

    for (case, wire, expected) in rows {
        // Act
        let resolved = resolved_nicknames(&config, wire);
        let dispatched = dispatched_nicknames(&router, wire);

        // Assert
        assert_eq!(resolved, dispatched, "{case}: resolver vs dispatch");
        assert_eq!(resolved, expected, "{case}: expected chain");
    }
}

#[test]
fn resolve_alias_value_glob_shadows_a_nickname_it_also_prefixes() {
    // Arrange: `claude-x-direct` is a model nickname AND matches both globs.
    let config = precedence_config();
    let router = router_for(&config);

    // Act
    let resolved = resolved_nicknames(&config, "claude-x-direct");

    // Assert
    assert_eq!(resolved, dispatched_nicknames(&router, "claude-x-direct"));
    assert_eq!(resolved, ["m-b", "m-c"]);
}

#[test]
fn resolve_alias_value_is_none_without_a_match_or_default() {
    // Arrange
    let config = config_with(&["m-a"], &[("fast", single("m-a"))]);

    // Act / Assert: positive control first, then the miss.
    assert!(matches!(
        resolve_alias_value(&config, "m-a"),
        Some(AliasValue::Single(name)) if name == "m-a"
    ));
    assert!(resolve_alias_value(&config, "unknown").is_none());
}

#[test]
fn alias_steps_flatten_to_the_router_expansion_for_nested_aliases() {
    // Arrange: `top` mixes a model, a two-deep alias, an unknown entry and
    // an alias that shadows a model nickname.
    let config = config_with(
        &["m-a", "m-b", "m-c", "m-d", "both"],
        &[
            ("top", chain(&["m-a", "mid", "ghost", "both"])),
            ("mid", chain(&["inner", "m-b"])),
            ("inner", chain(&["m-c", "ghost"])),
            ("both", single("m-d")),
        ],
    );
    let router = router_for(&config);

    // Act
    let steps = alias_steps(&config, &config.aliases["top"]).expect("within bound");
    let expanded: Vec<String> = router
        .resolve_v6_alias("top")
        .expect("within bound")
        .expect("top resolves")
        .iter()
        .map(|m| m.nickname.clone())
        .collect();

    // Assert
    let flattened: Vec<String> = steps.iter().flat_map(|s| s.models.clone()).collect();
    assert_eq!(flattened, expanded);
    assert_eq!(
        steps,
        vec![
            AliasStep {
                name: "m-a".into(),
                kind: AliasStepKind::Model,
                models: vec!["m-a".into()],
            },
            AliasStep {
                name: "mid".into(),
                kind: AliasStepKind::Alias,
                models: vec!["m-c".into(), "m-b".into()],
            },
            AliasStep {
                name: "both".into(),
                kind: AliasStepKind::Alias,
                models: vec!["m-d".into()],
            },
        ]
    );
}

/// `a0 -> a1 -> ... -> a(hops-1) -> model`: `hops` alias keys deep.
fn linear_chain_config(hops: usize) -> Config {
    let mut aliases = Vec::new();
    for i in 0..hops {
        let next = if i + 1 == hops {
            "model".to_string()
        } else {
            format!("a{}", i + 1)
        };
        aliases.push((format!("a{i}"), single(&next)));
    }
    let borrowed: Vec<(&str, AliasValue)> = aliases
        .iter()
        .map(|(k, v)| (k.as_str(), v.clone()))
        .collect();
    config_with(&["model"], &borrowed)
}

#[test]
fn alias_steps_errors_for_a_chain_deeper_than_the_recursion_cap() {
    // Arrange: a chain of alias keys that never reaches a model nickname
    // within ALIAS_MAX_RECURSION_DEPTH hops.
    let mut config = Config::default();
    for i in 0..ALIAS_MAX_RECURSION_DEPTH + 4 {
        config
            .aliases
            .insert(format!("a{i}"), single(&format!("a{}", i + 1)));
    }

    // Act
    let result = alias_steps(&config, &config.aliases["a0"]);

    // Assert
    let err = result.expect_err("the depth cap stops the walk");
    assert!(matches!(err, Error::Config(_)), "{err}");
}

#[test]
fn alias_steps_past_the_depth_bound_reports_the_documented_config_error() {
    // Arrange: ten alias keys, so nine alias edges from `a0` to `a9`.
    let config = linear_chain_config(10);

    // Act
    let result = alias_steps(&config, &config.aliases["a0"]);

    // Assert
    match result {
        Err(Error::Config(message)) => assert_eq!(
            message,
            "alias chain recursion exceeded depth 8; possible cycle that startup \
             validation missed -- run `routectl config check` to surface the \
             offending alias"
        ),
        other => panic!("expected the depth-bound config error, got {other:?}"),
    }
}

#[test]
fn the_depth_bound_agrees_across_steps_router_and_validator_at_every_length() {
    for hops in 1..=ALIAS_MAX_RECURSION_DEPTH + 3 {
        // Arrange
        let config = linear_chain_config(hops);
        let router = router_for(&config);

        // Act
        let steps = alias_steps(&config, &config.aliases["a0"]);
        let dispatch = router.resolve_v6_alias("a0");
        let validated = crate::validate_alias_chain_targets(&config);

        // Assert
        assert_eq!(steps.is_ok(), dispatch.is_ok(), "hops = {hops}");
        assert_eq!(validated.is_ok(), dispatch.is_ok(), "hops = {hops}");
        if let Ok(steps) = steps {
            assert_eq!(steps[0].models, ["model"], "hops = {hops}");
        }
    }
}

/// The alias-key step of dispatch for `root`, before seat placement, as
/// nicknames in dispatch order.
fn dispatched_alias_step(router: &Router, root: &str) -> Result<Option<Vec<String>>> {
    Ok(router
        .resolve_v6_alias(root)?
        .map(|chain| chain.iter().map(|m| m.nickname.clone()).collect()))
}

fn names(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_string()).collect()
}

fn name_set(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|item| (*item).to_string()).collect()
}

/// `r0 = ["before", "r1", "after"]`, then `r1 -> r2 -> ...` down to
/// `r(edges) = "end"`: `edges` alias edges from `r0` to the value holding
/// `end`, with `before` and `after` around the deep branch, and a valid
/// `default` to fall back to.
fn deep_branch_config(edges: usize) -> Config {
    let mut aliases = vec![("r0".to_string(), chain(&["before", "r1", "after"]))];
    for i in 1..=edges {
        let next = if i == edges {
            "end".to_string()
        } else {
            format!("r{}", i + 1)
        };
        aliases.push((format!("r{i}"), single(&next)));
    }
    aliases.push(("default".to_string(), single("backup")));
    let borrowed: Vec<(&str, AliasValue)> = aliases
        .iter()
        .map(|(k, v)| (k.as_str(), v.clone()))
        .collect();
    config_with(&["before", "end", "after", "backup"], &borrowed)
}

fn nested_dup_config() -> Config {
    config_with(
        &["m1", "m2"],
        &[
            ("outer", chain(&["inner", "m1"])),
            ("inner", chain(&["m2", "m1", "m2"])),
        ],
    )
}

fn nested_shadow_config() -> Config {
    config_with(
        &["m1", "m2", "choice"],
        &[
            ("outer", chain(&["choice", "m1"])),
            ("choice", chain(&["m2", "m1", "m2"])),
        ],
    )
}

fn unknown_only_config() -> Config {
    config_with(&["m1"], &[("outer", chain(&["ghost", "ghost2"]))])
}

fn empty_chain_config() -> Config {
    config_with(&["m1"], &[("outer", chain(&[]))])
}

fn cycle_config() -> Config {
    config_with(
        &["head", "tail", "backup"],
        &[
            ("a", chain(&["head", "b", "tail"])),
            ("b", single("a")),
            ("default", single("backup")),
        ],
    )
}

fn self_reference_config() -> Config {
    config_with(
        &["loop", "tail", "backup"],
        &[
            ("loop", chain(&["loop", "tail"])),
            ("default", single("backup")),
        ],
    )
}

/// One parity row: case name, config, root alias key, the expected
/// dispatch vector (`None` when the alias step yields no chain), and the
/// expected activation set.
type ParityRow = (
    &'static str,
    Config,
    &'static str,
    Option<&'static [&'static str]>,
    &'static [&'static str],
);

#[test]
fn activation_reaches_the_set_of_what_dispatch_expands_for_every_root() {
    // Arrange: one row per root; `None` is an alias step that yields no
    // chain. Configured and installed model sets are identical.
    let literal_glob = config_with(
        &["m2", "vis-hd-live"],
        &[
            ("vis-*", single("m2")),
            ("outer", single("vis-*")),
            ("outer2", single("vis-hd-live")),
        ],
    );
    let rows: [ParityRow; 9] = [
        (
            "nested-dup",
            nested_dup_config(),
            "outer",
            Some(&["m2", "m1", "m2", "m1"]),
            &["m1", "m2"],
        ),
        (
            "nested-shadow",
            nested_shadow_config(),
            "outer",
            Some(&["m2", "m1", "m2", "m1"]),
            &["m1", "m2"],
        ),
        (
            "shadow-control",
            config_with(
                &["m1", "m2", "choice"],
                &[("outer", chain(&["choice", "m1"]))],
            ),
            "outer",
            Some(&["choice", "m1"]),
            &["choice", "m1"],
        ),
        (
            "mixed-unknown",
            config_with(
                &["m1", "m2"],
                &[("outer", chain(&["ghost", "m1", "ghost2", "m2"]))],
            ),
            "outer",
            Some(&["m1", "m2"]),
            &["m1", "m2"],
        ),
        ("unknown-only", unknown_only_config(), "outer", None, &[]),
        ("empty chain", empty_chain_config(), "outer", None, &[]),
        (
            "literal-glob-ref",
            literal_glob.clone(),
            "outer",
            Some(&["m2"]),
            &["m2"],
        ),
        (
            "literal-glob-ref, wire-name-shaped entry",
            literal_glob,
            "outer2",
            Some(&["vis-hd-live"]),
            &["vis-hd-live"],
        ),
        (
            "eight-edge",
            deep_branch_config(8),
            "r0",
            Some(&["before", "end", "after"]),
            &["before", "end", "after"],
        ),
    ];

    let mut mismatches = Vec::new();
    for (case, config, root, expected_dispatch, expected_reached) in rows {
        let router = router_for(&config);

        // Act
        let dispatched = dispatched_alias_step(&router, root);
        let reached = crate::activation::reachable_from(&config, &config.aliases[root]);

        // Assert: every row is checked, so a regression names each row it breaks.
        let expected_dispatch = expected_dispatch.map(names);
        match dispatched {
            Ok(dispatched) if dispatched == expected_dispatch => {
                let dispatched_set: BTreeSet<String> = dispatched.into_iter().flatten().collect();
                if reached != dispatched_set {
                    mismatches.push(format!(
                        "{case}: activation {reached:?} vs dispatch {dispatched_set:?}"
                    ));
                }
            }
            other => mismatches.push(format!(
                "{case}: dispatch {other:?}, expected {expected_dispatch:?}"
            )),
        }
        if reached != name_set(expected_reached) {
            mismatches.push(format!(
                "{case}: activation {reached:?}, expected {expected_reached:?}"
            ));
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}

#[test]
fn past_the_depth_bound_dispatch_fails_the_chain_while_activation_keeps_the_siblings() {
    // Arrange: each root overflows the bound inside a branch, with a leaf
    // written after it and a valid `default` dispatch could fall back to.
    let rows: [(&str, Config, &str, &[&str]); 3] = [
        (
            "nine-edge",
            deep_branch_config(9),
            "r0",
            &["before", "after"],
        ),
        ("cycle", cycle_config(), "a", &["head", "tail"]),
        ("self-reference", self_reference_config(), "loop", &["tail"]),
    ];
    let documented = "alias chain recursion exceeded depth 8; possible cycle that startup \
                      validation missed -- run `routectl config check` to surface the \
                      offending alias";

    let mut mismatches = Vec::new();
    for (case, config, root, expected_reached) in rows {
        let router = router_for(&config);

        // Act
        let dispatched = dispatched_alias_step(&router, root);
        let routed = router.resolve_route(root, true);
        let steps = alias_steps(&config, &config.aliases[root]);
        let reached = crate::activation::reachable_from(&config, &config.aliases[root]);

        // Assert: every row is checked, so a regression names each row it breaks.
        match dispatched {
            Err(Error::Config(message)) if message == documented => {}
            other => mismatches.push(format!(
                "{case}: alias step {other:?}, expected the depth-bound error"
            )),
        }
        match routed {
            Err(Error::Config(message)) if message == documented => {}
            other => mismatches.push(format!(
                "{case}: route {:?}, expected the depth-bound error without fallback",
                other
                    .map(|chain| chain
                        .map(|c| c.iter().map(|m| m.nickname.clone()).collect::<Vec<_>>()))
            )),
        }
        match steps {
            Err(Error::Config(message)) if message == documented => {}
            other => mismatches.push(format!(
                "{case}: alias_steps {other:?}, expected the depth-bound error"
            )),
        }
        if reached != name_set(expected_reached) {
            mismatches.push(format!(
                "{case}: activation {reached:?}, expected {expected_reached:?}"
            ));
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}

#[test]
fn the_validator_accepts_only_the_parity_row_dispatch_can_expand_in_full() {
    // Arrange
    let rows: [(&str, Config, bool); 6] = [
        ("cycle", cycle_config(), false),
        ("self-reference", self_reference_config(), false),
        ("unknown-only", unknown_only_config(), false),
        ("empty chain", empty_chain_config(), false),
        ("eight-edge", deep_branch_config(8), true),
        ("nine-edge", deep_branch_config(9), false),
    ];

    for (case, config, accepted) in rows {
        // Act
        let verdict = crate::validate_alias_chain_targets(&config);

        // Assert
        assert_eq!(verdict.is_ok(), accepted, "{case}: {verdict:?}");
    }
}

/// Strips `//` comments, keeping every line, `use` lines included, so an
/// import scan sees what the module depends on.
fn without_comments(source: &str) -> String {
    source
        .lines()
        .map(|line| line.split("//").next().unwrap_or(""))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Strips `//` comments and `use` lines so a weld reads code that runs,
/// not prose about it or an import nothing calls.
fn code_only(source: &str) -> String {
    let mut in_use = false;
    source
        .lines()
        .filter(|line| {
            let trimmed = line.trim_start();
            if trimmed.starts_with("use ") || trimmed.starts_with("pub use ") {
                in_use = !trimmed.ends_with(';');
                return false;
            }
            if in_use {
                in_use = !trimmed.ends_with(';');
                return false;
            }
            true
        })
        .map(|line| line.split("//").next().unwrap_or(""))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The text of the top-level `fn {name}` in `source`, from its signature
/// to its closing brace at column 0.
fn fn_body<'a>(source: &'a str, name: &str) -> &'a str {
    let start = source
        .find(&format!("fn {name}<"))
        .or_else(|| source.find(&format!("fn {name}(")))
        .unwrap_or_else(|| panic!("no `fn {name}` in source"));
    let len = source[start..]
        .find("\n}")
        .unwrap_or_else(|| panic!("`fn {name}` has no closing brace"));
    &source[start..start + len]
}

#[test]
fn alias_precedence_and_expansion_live_only_in_the_shared_matcher() {
    // Arrange: the shared walk, the matcher that adapts it, the runtime
    // chain, and this reporting API.
    let walk = code_only(include_str!("../alias_walk.rs"));
    let walk_imports = without_comments(include_str!("../alias_walk.rs"));
    let matcher = code_only(include_str!("alias_match.rs"));
    let callers = [
        ("chain.rs", code_only(include_str!("chain.rs"))),
        (
            "alias_resolve.rs",
            code_only(include_str!("alias_resolve.rs")),
        ),
    ];
    let walked = ["aliases.get(", "ALIAS_DEPTH_BOUND"];
    let restated = [
        "aliases.get(",
        "longest_match(",
        "AliasPattern",
        "\"default\"",
        "ALIAS_MAX_RECURSION_DEPTH",
    ];
    let shared = ["ROUTE_PRECEDENCE", "route_match("];

    // Assert: positive control, the walk holds the traversal and its bound
    // and depends on nothing of the dispatch path.
    for needle in walked {
        assert!(walk.contains(needle), "alias_walk.rs lacks `{needle}`");
    }
    for needle in ["crate::router", "crate::factory", "Router", "alias_match"] {
        assert!(
            !walk_imports.contains(needle),
            "alias_walk.rs names `{needle}`"
        );
    }
    // The matcher holds precedence and adapts the walk, never re-walking.
    for needle in restated.iter().filter(|needle| **needle != "aliases.get(") {
        assert!(matcher.contains(needle), "alias_match.rs lacks `{needle}`");
    }
    assert!(
        matcher.contains("walk_value(") || matcher.contains("walk_entry("),
        "alias_match.rs bypasses the shared walk"
    );
    // Each adapter delegates to the shared walk itself, so neither can
    // regain a local walk while the other keeps the shared call.
    for (adapter, call) in [
        ("expand_value", "walk_value("),
        ("expand_entry", "walk_entry("),
    ] {
        let body = fn_body(&matcher, adapter);
        assert!(body.contains(call), "{adapter} bypasses `{call}`");
        for needle in [".get(", "ALIAS_MAX_RECURSION_DEPTH", "ALIAS_DEPTH_BOUND"] {
            assert!(!body.contains(needle), "{adapter} restates `{needle}`");
        }
    }
    for needle in ["aliases.get(", "depth >"] {
        assert!(
            !matcher.contains(needle),
            "alias_match.rs restates `{needle}`"
        );
    }
    let activation = include_str!("../activation.rs");
    let activation = without_comments(
        activation
            .split("#[cfg(test)]")
            .next()
            .expect("split yields a first part"),
    );
    // Activation adapts the walk with its own policy and depends on
    // nothing of the dispatch path.
    assert!(
        activation.contains("walk_value("),
        "activation.rs bypasses the shared walk"
    );
    for needle in [
        "aliases.get(",
        "MAX_ALIAS_DEPTH",
        "depth >",
        "crate::router",
        "crate::factory",
        "Router",
        "alias_match",
    ] {
        assert!(
            !activation.contains(needle),
            "activation.rs names `{needle}`"
        );
    }
    for (file, source) in &callers {
        for needle in restated {
            assert!(!source.contains(needle), "{file} restates `{needle}`");
        }
        for needle in shared {
            assert!(source.contains(needle), "{file} bypasses `{needle}`");
        }
        assert!(
            source.contains("expand_value(") || source.contains("expand_entry("),
            "{file} expands chains itself"
        );
    }
}
