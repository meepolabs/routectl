//! Alias nesting over the runtime bound is refused by the shared validation
//! suite. Depth counts alias-to-alias edges on one path; the finding names
//! the alias each over-long chain starts from.

use super::{MAX_ALIAS_DEPTH_FINDINGS, collect_config_validation};
use crate::config::{AliasValue, Config, ModelEntry};

/// Config holding `models` and `aliases`, each alias a chain in the order
/// given.
fn config_with(models: &[&str], aliases: &[(String, Vec<String>)]) -> Config {
    let mut config: Config = toml::from_str(
        "[providers.p]\nformat = \"openai-chat\"\nbase_url = \"https://example.com/v1\"\n\
         credential = \"env://K\"\nauth = \"bearer\"\n",
    )
    .expect("fixture parses");
    for model in models {
        config
            .models
            .insert((*model).to_string(), ModelEntry::new("p", "u"));
    }
    for (key, targets) in aliases {
        config
            .aliases
            .insert(key.clone(), AliasValue::Chain(targets.clone()));
    }
    config
}

fn alias(key: &str, targets: &[&str]) -> (String, Vec<String>) {
    (
        key.to_string(),
        targets.iter().map(|t| (*t).to_string()).collect(),
    )
}

/// `{prefix}0 -> {prefix}1 -> ... -> {prefix}{edges} -> end`: `edges` alias
/// edges below `{prefix}0`, whose last alias names `end`.
fn line(prefix: &str, edges: usize, end: &str) -> Vec<(String, Vec<String>)> {
    (0..=edges)
        .map(|i| {
            let next = if i == edges {
                end.to_string()
            } else {
                format!("{prefix}{}", i + 1)
            };
            (format!("{prefix}{i}"), vec![next])
        })
        .collect()
}

fn joined(parts: &[&[(String, Vec<String>)]]) -> Vec<(String, Vec<String>)> {
    parts.concat()
}

fn errors_of(models: &[&str], aliases: &[(String, Vec<String>)]) -> Vec<String> {
    collect_config_validation(&config_with(models, aliases)).errors
}

#[test]
fn the_refusal_names_the_alias_the_limit_and_the_path() {
    assert_eq!(errors_of(&["m"], &line("a", 8, "m")), Vec::<String>::new());
    assert_eq!(
        errors_of(&["m"], &line("a", 9, "m")),
        ["alias `a0`: nested 9 aliases deep, over the limit of 8: \
             a0 -> a1 -> a2 -> a3 -> a4 -> a5 -> a6 -> a7 -> a8 -> a9; \
             to shorten the path, point one of these aliases at a later one"]
    );
}

/// Case name, models, aliases, and the start of the one expected finding
/// (`None` when the config is accepted).
type EdgeRow<'a> = (
    &'a str,
    Vec<&'a str>,
    Vec<(String, Vec<String>)>,
    Option<&'a str>,
);

/// Each row is one alias edge away from the opposite verdict through the
/// rule it is named for.
#[test]
fn only_alias_edges_on_one_path_count() {
    let wide: Vec<String> = (0..40).map(|i| format!("m{i}")).collect();
    let wide_models: Vec<&str> = wide.iter().map(String::as_str).collect();
    let mut fallbacks = line("a", 8, "m0");
    for (_, targets) in &mut fallbacks {
        targets.extend(wide.iter().cloned());
    }
    let rows: Vec<EdgeRow> = vec![
        ("many leaf fallbacks", wide_models, fallbacks, None),
        (
            "many visits of one shallow alias",
            vec!["m"],
            joined(&[&[alias("top", &["b0"; 30])], &line("b", 7, "m")]),
            None,
        ),
        (
            "literal glob key named by an entry",
            vec!["m"],
            joined(&[&line("a", 8, "g-*"), &[alias("g-*", &["m"])]]),
            Some("alias `a0`: nested 9 "),
        ),
        (
            "entry a glob key only matches",
            vec!["m", "g-live"],
            joined(&[&line("a", 8, "g-live"), &[alias("g-*", &["m"])]]),
            None,
        ),
        (
            "alias key equal to a model nickname",
            vec!["m", "both"],
            joined(&[&line("a", 8, "both"), &[alias("both", &["m"])]]),
            Some("alias `a0`: nested 9 "),
        ),
        (
            "deep branch before a shallow sibling",
            vec!["m"],
            joined(&[
                &[alias("top", &["b0", "shallow", "m"])],
                &[alias("shallow", &["m"])],
                &line("b", 8, "m"),
            ]),
            Some("alias `top`: nested 9 "),
        ),
        (
            "deep branch after a shallow sibling",
            vec!["m"],
            joined(&[
                &[alias("top", &["m", "shallow", "b0"])],
                &[alias("shallow", &["m"])],
                &line("b", 8, "m"),
            ]),
            Some("alias `top`: nested 9 "),
        ),
    ];

    for (case, models, aliases, expected) in rows {
        let errors = errors_of(&models, &aliases);

        match expected {
            None => assert!(errors.is_empty(), "{case}: {errors:?}"),
            Some(start) => {
                assert_eq!(errors.len(), 1, "{case}: {errors:?}");
                assert!(errors[0].starts_with(start), "{case}: {errors:?}");
            }
        }
    }
}

/// `s0..s4` (four edges) is reached directly by `near` and through four or
/// five more aliases by the `far` line. Names decide which is walked first,
/// so both orders are rows.
#[test]
fn a_suffix_shared_at_two_depths_counts_in_full_for_each_path() {
    for (case, near, far) in [
        ("shallow path first", "a", "z"),
        ("deep path first", "z", "a"),
    ] {
        let shared = |far_edges| {
            joined(&[
                &[alias(near, &["s0"])],
                &line(far, far_edges, "s0"),
                &line("s", 4, "m"),
            ])
        };

        let accepted = errors_of(&["m"], &shared(3));
        let refused = errors_of(&["m"], &shared(4));

        assert!(accepted.is_empty(), "{case}: {accepted:?}");
        assert_eq!(refused.len(), 1, "{case}: {refused:?}");
        let start = format!("alias `{far}0`: nested 9 ");
        assert!(refused[0].starts_with(&start), "{case}: {refused:?}");
    }
}

/// Every layer names the next one twice, so the number of paths doubles per
/// layer while the number of aliases grows by one.
#[test]
fn a_subgraph_shared_by_many_paths_is_walked_once() {
    let layers: Vec<(String, Vec<String>)> = line("a", 64, "m")
        .into_iter()
        .map(|(key, targets)| (key, [targets.clone(), targets].concat()))
        .collect();

    let errors = errors_of(&["m"], &layers);

    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(
        errors[0].starts_with("alias `a0`: nested 64 aliases deep, over the limit of 8: "),
        "{errors:?}"
    );
}

#[test]
fn a_cycle_is_reported_once_with_no_depth_finding() {
    let ring = line("a", 11, "a0");
    let fed = joined(&[
        &line("f", 11, "x"),
        &[alias("x", &["y"]), alias("y", &["x"])],
    ]);
    let with_deep_branch = joined(&[
        &[alias("top", &["loop", "b0"]), alias("loop", &["loop"])],
        &line("b", 8, "m"),
    ]);
    let rows = [
        (
            "cycle longer than the limit",
            ring,
            "alias `a0`: cycle detected: a0 -> a1",
        ),
        (
            "long path into a cycle",
            fed,
            "alias `x`: cycle detected: x -> y -> x",
        ),
        (
            "alias with a cycle and an over-long branch",
            with_deep_branch,
            "alias `loop`: cycle detected: loop -> loop",
        ),
    ];

    for (case, aliases, start) in rows {
        let errors = errors_of(&["m"], &aliases);

        assert_eq!(errors.len(), 1, "{case}: {errors:?}");
        assert!(errors[0].starts_with(start), "{case}: {errors:?}");
    }
}

#[test]
fn an_over_long_chain_apart_from_a_cycle_is_still_reported() {
    let aliases = joined(&[&[alias("loop", &["loop"])], &line("a", 9, "m")]);

    let errors = errors_of(&["m"], &aliases);

    assert_eq!(errors.len(), 2, "{errors:?}");
    assert!(
        errors[0].starts_with("alias `loop`: cycle detected"),
        "{errors:?}"
    );
    assert!(errors[1].starts_with("alias `a0`: nested 9 "), "{errors:?}");
}

#[test]
fn aliases_over_the_limit_through_one_chain_share_one_finding() {
    let mut aliases = line("c", 8, "m");
    for i in 10..60 {
        aliases.push(alias(&format!("root{i}"), &["c0"]));
    }
    aliases.push(alias("outer", &["root42"]));

    let errors = errors_of(&["m"], &aliases);

    assert_eq!(
        errors,
        [
            "alias `outer`: nested 10 aliases deep, over the limit of 8: \
             outer -> root42 -> c0 -> c1 -> c2 -> c3 -> c4 -> c5 -> c6 -> c7 -> ...; \
             to shorten the path, point one of these aliases at a later one \
             (other aliases over the limit through `c0`: 50)"
        ]
    );
}

#[test]
fn separate_over_long_chains_are_separate_findings_up_to_a_ceiling() {
    let chains = |count: usize| {
        let lines: Vec<_> = (0..count)
            .flat_map(|i| line(&format!("chain{i}-"), 9, "m"))
            .collect();
        errors_of(&["m"], &lines)
    };

    let at = chains(MAX_ALIAS_DEPTH_FINDINGS);
    let over = chains(MAX_ALIAS_DEPTH_FINDINGS + 2);

    assert_eq!(at.len(), MAX_ALIAS_DEPTH_FINDINGS, "{at:?}");
    for (i, error) in at.iter().enumerate() {
        assert!(
            error.starts_with(&format!("alias `chain{i}-0`: ")),
            "{error}"
        );
    }
    assert_eq!(over[..MAX_ALIAS_DEPTH_FINDINGS], at[..]);
    assert_eq!(
        over[MAX_ALIAS_DEPTH_FINDINGS..],
        ["aliases: other chains nested over the limit of 8: 2"]
    );
}

#[test]
fn names_in_a_depth_finding_are_rendered_safely() {
    let long = "n".repeat(routectl_core::MAX_PROVIDER_NAME_BYTES + 1);
    let aliases = joined(&[
        &[alias("a\u{1b}[31mb\nc", &[&long]), alias(&long, &["c0"])],
        &line("c", 7, "m"),
    ]);

    let errors = errors_of(&["m"], &aliases);

    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(
        errors[0].contains(": abc -> <129-byte name withheld> -> c0 -> "),
        "{errors:?}"
    );
    assert!(!errors[0].chars().any(char::is_control), "{errors:?}");
}
