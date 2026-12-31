//! A declared move that names its destination: the moved element is compared
//! with the one it became, and nothing else about it is excused.

use serde_json::{Value, json};

use super::{DiffOutcome, MAX_DIFF_DEPTH, MAX_DIFF_NODES, Walker, diff};
use crate::wire_check::edits::{DeclaredEdit, EditKind, EditSite, PathClass};
use crate::wire_check::lane::LaneClass;
use crate::wire_check::path::WirePath;

fn moved(from: usize, to: usize) -> DeclaredEdit {
    DeclaredEdit::relocate_element(EditSite::Cloak, "/tools", from, to)
        .unwrap_or_else(|e| panic!("move {from} -> {to} refused: {e}"))
}

fn moved_somewhere(from: usize) -> DeclaredEdit {
    declared(format!("/tools/{from}"), EditKind::Relocate)
}

fn renamed(index: usize) -> DeclaredEdit {
    declared(format!("/tools/{index}/name"), EditKind::Rewrite)
}

fn declared(path: String, kind: EditKind) -> DeclaredEdit {
    DeclaredEdit::new(EditSite::Cloak, path.clone(), kind)
        .unwrap_or_else(|e| panic!("{path} refused: {e}"))
}

fn tool(name: &str, about: &str) -> Value {
    json!({"name": name, "description": about, "input_schema": {"required": [about]}})
}

fn body(tools: Vec<Value>) -> Value {
    json!({"tools": tools})
}

fn fidelity(input: &Value, output: &Value, edits: &[DeclaredEdit]) -> DiffOutcome {
    diff(input, output, LaneClass::Fidelity, edits)
}

fn found(outcome: &DiffOutcome) -> Vec<String> {
    let findings = outcome.findings.iter();
    findings
        .map(|f| format!("{} {}", f.class.label(), f.path.as_str()))
        .collect()
}

/// Four tools, sent as `x-a, x-b, x-c, x-d`: `c` and `a` change places, all
/// but `d` are renamed.
fn client() -> Value {
    body(vec![
        tool("c", "third"),
        tool("b", "second"),
        tool("a", "first"),
        tool("x-d", "fourth"),
    ])
}

fn sent() -> Vec<Value> {
    vec![
        tool("x-a", "first"),
        tool("x-b", "second"),
        tool("x-c", "third"),
        tool("x-d", "fourth"),
    ]
}

fn sort_edits() -> Vec<DeclaredEdit> {
    vec![renamed(0), renamed(1), renamed(2), moved(0, 2), moved(2, 0)]
}

/// A row name, the change made to the sent tools, and what is reported.
type Planted = (&'static str, Plant, &'static [&'static str]);

type Plant = fn(&mut Vec<Value>);

#[test]
fn a_difference_beside_declared_moves_is_reported_once_at_its_own_element() {
    let rows: [Planted; 10] = [
        ("nothing planted", |_| {}, &[]),
        (
            "member changed",
            |t| t[0]["description"] = json!("other"),
            &["changed /tools/2/description"],
        ),
        (
            "member removed",
            |t| {
                t[2].as_object_mut().and_then(|t| t.remove("description"));
            },
            &["missing /tools/0/description"],
        ),
        (
            "member added",
            |t| t[0]["strict"] = json!(true),
            &["added /tools/2/strict"],
        ),
        (
            "changes in both moved elements",
            |t| {
                t[0]["description"] = json!("other");
                t[2]["description"] = json!("another");
            },
            &[
                "changed /tools/2/description",
                "changed /tools/0/description",
            ],
        ),
        (
            "name of an element nobody renamed",
            |t| t[3]["name"] = json!("x-e"),
            &["changed /tools/3/name"],
        ),
        (
            "first sent element lost",
            |t| {
                t.remove(0);
            },
            &["missing /tools/2"],
        ),
        (
            "a later moved element lost",
            |t| {
                t.remove(2);
            },
            &["missing /tools/0"],
        ),
        (
            "an element nobody sent",
            |t| t.insert(1, tool("x-ab", "extra")),
            &["added /tools/1"],
        ),
        (
            "element replaced by a scalar",
            |t| t[0] = json!(7),
            &["changed /tools/2"],
        ),
    ];
    for (name, plant, expected) in rows {
        let mut tools = sent();
        plant(&mut tools);

        let outcome = fidelity(&client(), &body(tools), &sort_edits());

        assert_eq!(found(&outcome), expected, "row {name}");
        assert!(!outcome.truncated, "row {name}");
    }
}

/// Only the declared places are excused: an equal element that stands
/// elsewhere is reported, one that a plain Relocate would let pass.
#[test]
fn an_element_that_is_not_where_its_move_says_is_reported() {
    let input = json!({"tools": ["a", "b", "c", "d"]});
    let output = json!({"tools": ["b", "a", "d", "c"]});

    let precise = fidelity(&input, &output, &[moved(0, 1), moved(1, 0)]);
    let honored = fidelity(
        &input,
        &json!({"tools": ["b", "a", "c", "d"]}),
        &[moved(0, 1), moved(1, 0)],
    );
    let missed = fidelity(
        &input,
        &json!({"tools": ["a", "b", "c", "d"]}),
        &[moved(0, 1), moved(1, 0)],
    );

    assert_eq!(found(&precise), ["moved /tools/2"]);
    assert_eq!(found(&honored), Vec::<String>::new());
    assert_eq!(found(&missed), ["moved /tools/1"]);
}

/// A removed element takes no place, so the ones after it are moved to their
/// place among the elements that are left.
#[test]
fn moves_are_counted_among_the_elements_no_removal_names() {
    let input = json!({"tools": ["gone", "c", "b", "a"]});
    let output = json!({"tools": ["a", "b", "c"]});
    let gone = declared("/tools/0".into(), EditKind::Remove);

    let outcome = fidelity(&input, &output, &[gone, moved(1, 2), moved(3, 0)]);

    assert_eq!(found(&outcome), Vec::<String>::new());
}

/// Moves that do not describe one whole reordering say nothing about where an
/// element went: the result is the one the same moves without destinations
/// give, a finding for each real difference included.
#[test]
fn moves_that_are_no_reordering_mean_what_moves_without_a_destination_do() {
    let rows: [(&str, Vec<DeclaredEdit>); 8] = [
        (
            "two destinations for one element, the first one right",
            vec![moved(0, 2), moved(0, 1), moved(2, 0)],
        ),
        (
            "two destinations for one element, the last one right",
            vec![moved(0, 1), moved(0, 2), moved(2, 0)],
        ),
        (
            "one destination missing",
            vec![moved(0, 2), moved_somewhere(2)],
        ),
        ("just out of range", vec![moved(0, 4), moved(3, 0)]),
        ("largest index", vec![moved(0, usize::MAX), moved(2, 0)]),
        ("used twice", vec![moved(0, 2), moved(2, 2)]),
        ("the place of an unmoved element", vec![moved(0, 3)]),
        (
            "from an element the client did not send",
            vec![moved(0, 2), moved(2, 0), moved(7, 1)],
        ),
    ];
    for (name, moves) in rows {
        for (kind, plant) in [
            ("none", (|_| {}) as fn(&mut Vec<Value>)),
            ("changed", |t| t[0]["description"] = json!("other")),
            ("lost", |t| {
                t.remove(2);
            }),
        ] {
            let mut tools = sent();
            plant(&mut tools);
            let output = body(tools);
            let renames = [renamed(0), renamed(1), renamed(2)];
            let plain = moves
                .iter()
                .map(|m| declared(m.path().to_string(), EditKind::Relocate));
            let without: Vec<DeclaredEdit> = renames.iter().cloned().chain(plain).collect();
            let with: Vec<DeclaredEdit> = renames.iter().cloned().chain(moves.clone()).collect();

            let outcome = fidelity(&client(), &output, &with);

            assert_eq!(
                outcome,
                fidelity(&client(), &output, &without),
                "row {name}, {kind}"
            );
            assert!(!outcome.findings.is_empty(), "row {name}, {kind}");
        }
    }
}

/// An element an Add names takes a place in the output, so destinations no
/// longer count the client's elements and the moves of that array fall back.
#[test]
fn moves_beside_a_declared_addition_mean_what_moves_without_a_destination_do() {
    let mut tools = sent();
    tools[0]["description"] = json!("other");
    tools.push(tool("x-new", "new"));
    let output = body(tools);
    let added = declared("/tools/4".into(), EditKind::Add);
    let renames = [renamed(0), renamed(1), renamed(2), added];
    let with = [&renames[..], &[moved(0, 2), moved(2, 0)]].concat();
    let without = [&renames[..], &[moved_somewhere(0), moved_somewhere(2)]].concat();

    let outcome = fidelity(&client(), &output, &with);

    assert_eq!(outcome, fidelity(&client(), &output, &without));
    assert!(!outcome.findings.is_empty());
}

#[test]
fn moves_of_one_array_leave_every_other_array_alone() {
    let input = json!({"tools": ["b", "a"], "other": [["b", "a"]]});
    let output = json!({"tools": ["a", "b"], "other": [["a", "b"]]});

    let outcome = fidelity(&input, &output, &[moved(0, 1), moved(1, 0)]);

    assert_eq!(outcome.findings.len(), 1);
    assert_eq!(outcome.findings[0].class, PathClass::Moved);
    assert!(outcome.findings[0].path.as_str().starts_with("/other/0/"));
}

/// `count` renamed tools in reverse order, every one of them moved.
fn reversed(count: usize) -> (Value, Value, Vec<DeclaredEdit>) {
    let about = |n: usize| format!("tool {n}");
    let input = (0..count).map(|n| tool(&format!("t{n}"), &about(n)));
    let output = (0..count)
        .rev()
        .map(|n| tool(&format!("x-t{n}"), &about(n)));
    let edits = (0..count)
        .flat_map(|n| [renamed(n), moved(n, count - 1 - n)])
        .collect();
    (body(input.collect()), body(output.collect()), edits)
}

/// Every element is charged before the array is put in order, and every edit
/// when the register is indexed, so the order itself costs nothing more.
#[test]
fn putting_an_array_in_order_costs_no_more_than_its_elements_and_edits() {
    let count = 1_000;
    let numbers: Vec<usize> = (0..count).collect();
    let input = json!({"tools": numbers});
    let output = json!({"tools": numbers.iter().rev().collect::<Vec<_>>()});
    let edits: Vec<DeclaredEdit> = (0..count).map(|n| moved(n, count - 1 - n)).collect();
    let mut walker = Walker::new(&edits);
    let indexed = walker.visited;

    walker.compare(&input, &output, &WirePath::root(), 0);

    assert!(!walker.truncated);
    assert!(walker.findings.is_empty());
    assert_eq!(indexed, count);
    // The root and the list, the elements of both arrays, and one comparison
    // per element.
    assert_eq!(walker.visited - indexed, 2 + 2 * count + count);
}

/// The changed element is met from both ends of the list and again by the walk
/// between them, and compared once.
#[test]
fn a_changed_element_of_an_ordered_array_is_compared_once() {
    let input = json!({"tools": ["a", "b", "c"]});
    let output = json!({"tools": ["c", "other", "a"]});
    let edits = [moved(0, 2), moved(2, 0)];
    let mut walker = Walker::new(&edits);
    let indexed = walker.visited;

    walker.compare(&input, &output, &WirePath::root(), 0);

    // The root and the list, six elements, three comparisons, one finding, and
    // a fingerprint of the changed element on each side.
    assert_eq!(walker.visited - indexed, 2 + 6 + 3 + 1 + 2);
    assert_eq!(found(&walker.finish()), ["changed /tools/1"]);
}

type Declare = fn(usize) -> DeclaredEdit;

/// Moves that put nothing in order leave the whole budget to the rest of the
/// body: this list and its moves alone use all but a few nodes of it.
#[test]
fn moves_that_are_no_reordering_leave_a_later_change_within_the_budget() {
    let count = MAX_DIFF_NODES / 6 - 1;
    let input = json!({"tools": (0..count).collect::<Vec<_>>(), "z": 0});
    let output = json!({"tools": (1..count).chain([0]).collect::<Vec<_>>(), "z": 1});
    let rows: [(&str, Declare); 2] = [
        ("no destinations", moved_somewhere),
        ("one place for all", |from| moved(from, 0)),
    ];
    for (name, declare) in rows {
        let edits: Vec<DeclaredEdit> = (0..count).map(declare).collect();

        let outcome = fidelity(&input, &output, &edits);

        assert_eq!(found(&outcome), ["changed /z"], "row {name}");
        assert!(!outcome.truncated, "row {name}");
    }
}

/// The outcome when `left` nodes of the budget remain for the bodies.
fn within(left: usize, input: &Value, output: &Value, edits: &[DeclaredEdit]) -> DiffOutcome {
    let mut walker = Walker::new(edits);
    walker.visited = MAX_DIFF_NODES - left;
    walker.compare(input, output, &WirePath::root(), 0);
    walker.pair_relocations();
    walker.finish()
}

/// The outcome at every budget up to the first that lets the check finish.
fn at_every_budget(input: &Value, output: &Value, edits: &[DeclaredEdit]) -> Vec<DiffOutcome> {
    let mut outcomes = Vec::new();
    while outcomes.last().is_none_or(|o: &DiffOutcome| o.truncated) {
        outcomes.push(within(outcomes.len(), input, output, edits));
    }
    outcomes
}

fn without_destinations(edits: &[DeclaredEdit]) -> Vec<DeclaredEdit> {
    let plain = |e: &DeclaredEdit| declared(e.path().to_string(), e.kind());
    edits.iter().map(plain).collect()
}

/// The budget that finishes the check of the unchanged body, and one node to
/// record a finding, are enough to name a change. A finding made with some
/// budget is there with every larger one.
#[test]
fn a_change_in_a_moved_element_is_named_by_every_budget_that_reaches_it() {
    let unchanged = at_every_budget(&client(), &body(sent()), &sort_edits()).len() - 1;
    let rows: [Planted; 4] = [
        (
            "one change",
            |t| t[0]["description"] = json!("other"),
            &["changed /tools/2/description"],
        ),
        (
            "the last member",
            |t| t[2]["strict"] = json!(true),
            &["added /tools/0/strict"],
        ),
        (
            "both ends",
            |t| {
                t[0]["description"] = json!("other");
                t[3]["description"] = json!("another");
            },
            &[
                "changed /tools/2/description",
                "changed /tools/3/description",
            ],
        ),
        (
            "every element",
            |t| t.iter_mut().for_each(|t| t["description"] = json!("other")),
            &[
                "changed /tools/2/description",
                "changed /tools/1/description",
                "changed /tools/0/description",
                "changed /tools/3/description",
            ],
        ),
    ];
    for (name, plant, expected) in rows {
        let mut tools = sent();
        plant(&mut tools);

        let outcomes = at_every_budget(&client(), &body(tools), &sort_edits());

        let mut known: Vec<String> = Vec::new();
        for (left, outcome) in outcomes.iter().enumerate() {
            let now = found(outcome);
            let lost: Vec<_> = known.iter().filter(|f| !now.contains(f)).collect();
            assert!(lost.is_empty(), "row {name}, {left} nodes left: {lost:?}");
            assert!(now.len() <= expected.len(), "row {name}, {left}: {now:?}");
            assert!(
                left <= unchanged || !now.is_empty(),
                "row {name}, {left} nodes left: nothing is named"
            );
            known = now;
        }
        assert_eq!(known, expected, "row {name}");
    }
}

/// True when two findings are at one path, or one is inside the other. An
/// added element is named where it was sent, every other one where the client
/// had it, so the two kinds are told apart.
fn names_one_twice(outcome: &DiffOutcome) -> bool {
    let places: Vec<(bool, &str)> = outcome
        .findings
        .iter()
        .map(|f| {
            let path = f.path.as_str();
            let is_element = path.matches('/').count() == 2;
            (f.class == PathClass::Added && is_element, path)
        })
        .collect();
    let holds = |outer: &(bool, &str), inner: &(bool, &str)| {
        let rest = inner.1.strip_prefix(outer.1);
        outer.0 == inner.0 && rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    };
    places.iter().enumerate().any(|(at, inner)| {
        let mut others = places.iter().enumerate().filter(|&(other, _)| other != at);
        others.any(|(_, outer)| holds(outer, inner))
    })
}

/// Where the sent elements do not stand at their declared places, a check cut
/// short may name members of an element that a finished one calls missing. It
/// names something from the first difference it met, and wherever moves without
/// destinations would, and nothing twice.
#[test]
fn a_difference_in_the_order_once_met_is_never_left_unnamed_or_named_twice() {
    let rows: [(&str, Plant); 8] = [
        ("one more first", |t| t.insert(0, tool("x-0", "extra"))),
        ("one more last", |t| t.push(tool("x-e", "extra"))),
        ("first lost", |t| {
            t.remove(0);
        }),
        ("last lost", |t| {
            t.pop();
        }),
        ("last sent first", |t| t.rotate_right(1)),
        ("one more at both ends", |t| {
            t.insert(0, tool("x-0", "extra"));
            t.push(tool("x-e", "extra"));
        }),
        ("one more first, next changed", |t| {
            t.insert(0, tool("x-0", "extra"));
            t[1]["description"] = json!("other");
        }),
        ("one more first, last changed", |t| {
            t.insert(0, tool("x-0", "extra"));
            t[4]["description"] = json!("other");
        }),
    ];
    for (name, plant) in rows {
        let mut tools = sent();
        plant(&mut tools);
        let output = body(tools);
        let plain = without_destinations(&sort_edits());

        let outcomes = at_every_budget(&client(), &output, &sort_edits());

        let mut is_named = false;
        for (left, outcome) in outcomes.iter().enumerate() {
            let now = found(outcome);
            assert!(!names_one_twice(outcome), "row {name}, {left}: {now:?}");
            is_named |= !within(left, &client(), &output, &plain).findings.is_empty();
            is_named |= !now.is_empty();
            assert_eq!(!now.is_empty(), is_named, "row {name}, {left} nodes left");
        }
        assert!(is_named, "row {name}");
    }
}

#[test]
fn moves_past_the_node_budget_stop_the_check_as_unfinished() {
    let (input, output, edits) = reversed(25_000);

    let outcome = fidelity(&input, &output, &edits);

    assert!(outcome.truncated);
}

#[test]
fn a_moved_element_past_the_depth_cap_stops_the_check_as_unfinished() {
    let nested = |leaf: i32, depth: usize| (0..depth).fold(json!(leaf), |inner, _| json!([inner]));
    // The root object is level 0, the list level 1, its elements level 2.
    for (depth, is_truncated) in [(MAX_DIFF_DEPTH - 2, false), (MAX_DIFF_DEPTH - 1, true)] {
        let input = json!({"tools": [nested(1, depth), nested(2, depth)]});
        let output = json!({"tools": [nested(2, depth), nested(1, depth)]});

        let outcome = fidelity(&input, &output, &[moved(0, 1), moved(1, 0)]);

        assert_eq!(outcome.truncated, is_truncated, "depth {depth}");
        assert!(outcome.findings.is_empty(), "depth {depth}");
    }
}
