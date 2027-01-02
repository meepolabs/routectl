//! The bounded alias walk under a strict policy (overflow fails the walk)
//! and a skip policy (overflow drops only the overflowing branch).

use std::collections::BTreeMap;
use std::convert::Infallible;

use super::*;

#[derive(Debug, PartialEq, Eq)]
struct Overflowed;

fn single(target: &str) -> AliasValue {
    AliasValue::Single(target.to_string())
}

fn chain(targets: &[&str]) -> AliasValue {
    AliasValue::Chain(targets.iter().map(|t| (*t).to_string()).collect())
}

fn table(entries: &[(&str, AliasValue)]) -> BTreeMap<String, AliasValue> {
    entries
        .iter()
        .map(|(key, value)| ((*key).to_string(), value.clone()))
        .collect()
}

/// `r0 = ["before", "r1", "after"]`, `r1 = "r2"`, ..., `r{edges} = "end"`:
/// walking `r0` at depth 0 crosses `edges` alias edges to reach `end`.
fn edge_chain(edges: usize) -> BTreeMap<String, AliasValue> {
    let mut aliases = table(&[("r0", chain(&["before", "r1", "after"]))]);
    for i in 1..=edges {
        let next = if i == edges {
            "end".to_string()
        } else {
            format!("r{}", i + 1)
        };
        aliases.insert(format!("r{i}"), single(&next));
    }
    aliases
}

/// Walks `root` from depth 0, failing on overflow; returns the leaves.
fn walk_strict(
    aliases: &BTreeMap<String, AliasValue>,
    root: &str,
) -> Result<Vec<String>, Overflowed> {
    let mut leaves = Vec::new();
    walk_value(
        aliases,
        &aliases[root],
        0,
        &mut || Err(Overflowed),
        &mut |entry: &str| {
            leaves.push(entry.to_string());
            true
        },
    )?;
    Ok(leaves)
}

/// Walks `root` from depth 0, skipping an overflowing branch; returns the
/// leaves and how many branches overflowed.
fn walk_skipping(aliases: &BTreeMap<String, AliasValue>, root: &str) -> (Vec<String>, usize) {
    let mut leaves = Vec::new();
    let mut overflows = 0;
    let Ok(()) = walk_value::<Infallible>(
        aliases,
        &aliases[root],
        0,
        &mut || {
            overflows += 1;
            Ok(())
        },
        &mut |entry: &str| {
            leaves.push(entry.to_string());
            true
        },
    );
    (leaves, overflows)
}

#[test]
fn a_strict_walk_accepts_eight_edges_and_fails_at_nine() {
    let rows = [
        ("eight edges", 8, Ok(vec!["before", "end", "after"])),
        ("nine edges", 9, Err(Overflowed)),
    ];
    for (name, edges, expected) in rows {
        // Arrange
        let aliases = edge_chain(edges);

        // Act
        let walked = walk_strict(&aliases, "r0");

        // Assert
        let expected = expected.map(|leaves| leaves.iter().map(ToString::to_string).collect());
        assert_eq!(walked, expected, "{name}");
    }
}

#[test]
fn a_skipping_walk_drops_only_the_overflowing_branch() {
    // Arrange
    let aliases = edge_chain(9);

    // Act
    let (leaves, overflows) = walk_skipping(&aliases, "r0");

    // Assert: the sibling after the overflowing branch is still walked.
    assert_eq!(leaves, ["before", "after"]);
    assert_eq!(overflows, 1);
}

#[test]
fn walk_entry_classifies_alias_leaf_and_unknown_entries() {
    let aliases = table(&[("inner", single("m1"))]);
    let rows = [
        ("alias key", "inner", WalkedEntry::Alias, vec!["m1"]),
        ("leaf", "m2", WalkedEntry::Leaf, vec!["m2"]),
        ("unknown", "ghost", WalkedEntry::Unknown, vec![]),
    ];
    for (name, entry, expected_kind, expected_leaves) in rows {
        // Arrange
        let mut leaves = Vec::new();

        // Act
        let kind = walk_entry(
            &aliases,
            entry,
            0,
            &mut || Err(Overflowed),
            &mut |e: &str| {
                let known = e != "ghost";
                if known {
                    leaves.push(e.to_string());
                }
                known
            },
        );

        // Assert
        assert_eq!(kind, Ok(expected_kind), "{name}");
        assert_eq!(leaves, expected_leaves, "{name}");
    }
}

#[test]
fn an_alias_key_that_is_also_a_leaf_name_descends_instead_of_being_a_leaf() {
    // Arrange: `choice` is an alias key AND a name the leaf callback accepts.
    let aliases = table(&[("choice", chain(&["m2", "m1", "m2"]))]);
    let mut offered = Vec::new();

    // Act
    let kind = walk_entry(
        &aliases,
        "choice",
        0,
        &mut || Err(Overflowed),
        &mut |e: &str| {
            offered.push(e.to_string());
            true
        },
    );

    // Assert
    assert_eq!(kind, Ok(WalkedEntry::Alias));
    assert_eq!(offered, ["m2", "m1", "m2"]);
}

#[test]
fn cycles_terminate_under_both_policies() {
    let self_reference = table(&[("loop", chain(&["loop", "tail"]))]);
    let two_key = table(&[("a", chain(&["head", "b", "tail"])), ("b", single("a"))]);
    let rows = [
        // `loop` is walked at depths 0..=8, each offering `tail` on return.
        ("self-reference", &self_reference, "loop", vec!["tail"; 9]),
        // `a` is walked at the even depths 0..=8; `b` overflows at depth 9.
        (
            "two-key cycle",
            &two_key,
            "a",
            [vec!["head"; 5], vec!["tail"; 5]].concat(),
        ),
    ];
    for (name, aliases, root, expected_skipped_leaves) in rows {
        // Act
        let strict = walk_strict(aliases, root);
        let (skipped_leaves, overflows) = walk_skipping(aliases, root);

        // Assert
        assert_eq!(strict, Err(Overflowed), "{name}");
        assert_eq!(skipped_leaves, expected_skipped_leaves, "{name}");
        assert_eq!(overflows, 1, "{name}");
    }
}
