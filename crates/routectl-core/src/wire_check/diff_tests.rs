use serde_json::{Value, json};

use super::{DiffOutcome, Finding, MAX_DIFF_DEPTH, MAX_DIFF_NODES, Walker, diff};
use crate::wire_check::edits::{DeclaredEdit, EditKind, EditSite, PathClass};
use crate::wire_check::lane::LaneClass;
use crate::wire_check::path::WirePath;

fn edit(pattern: &'static str, kind: EditKind) -> DeclaredEdit {
    DeclaredEdit::new(EditSite::FieldRepair, pattern, kind)
        .unwrap_or_else(|e| panic!("pattern {pattern:?} refused: {e}"))
}

/// A finding at `pointer`, each all-digit segment an array index and every
/// other segment an object key.
fn finding(pointer: &str, class: PathClass) -> Finding {
    let path = pointer
        .split('/')
        .skip(1)
        .fold(WirePath::root(), |path, segment| {
            match segment.parse::<usize>() {
                Ok(index) => path.index(index),
                Err(_) => path.child(segment),
            }
        });
    Finding { path, class }
}

fn fidelity(input: &Value, output: &Value, edits: &[DeclaredEdit]) -> DiffOutcome {
    diff(input, output, LaneClass::Fidelity, edits)
}

/// `0` nested inside `depth` single-element arrays, built iteratively.
fn nested(depth: usize) -> Value {
    (0..depth).fold(json!(0), |inner, _| Value::Array(vec![inner]))
}

/// Unwind a value built by [`nested`] one level at a time; the recursive
/// `Drop` of `Value` would overflow the test thread's stack at full depth.
fn dismantle(mut value: Value) {
    while let Value::Array(items) = &mut value {
        match items.pop() {
            Some(inner) => value = inner,
            None => return,
        }
    }
}

#[test]
fn fidelity_rules_classify_each_difference() {
    let rows: [(&str, Value, Value, Vec<Finding>); 9] = [
        (
            "key reorder",
            json!({"a": 1, "b": {"c": 2, "d": 3}}),
            json!({"b": {"d": 3, "c": 2}, "a": 1}),
            vec![],
        ),
        (
            "integer vs float",
            json!({"n": 1}),
            json!({"n": 1.0}),
            vec![],
        ),
        (
            "negative integer vs float",
            json!({"n": -3}),
            json!({"n": -3.0}),
            vec![],
        ),
        (
            "string vs number",
            json!({"n": "1"}),
            json!({"n": 1}),
            vec![finding("/n", PathClass::Changed)],
        ),
        (
            "absent key",
            json!({"a": 1, "b": 2}),
            json!({"a": 1}),
            vec![finding("/b", PathClass::Missing)],
        ),
        (
            "extra key",
            json!({"a": 1}),
            json!({"a": 1, "b": 2}),
            vec![finding("/b", PathClass::Added)],
        ),
        (
            "swapped array elements",
            json!({"t": [{"x": 1}, {"y": 2}]}),
            json!({"t": [{"y": 2}, {"x": 1}]}),
            vec![finding("/t/0", PathClass::Moved)],
        ),
        (
            "cross-parent move",
            json!({"a": [{"k": 1}], "b": []}),
            json!({"a": [], "b": [{"k": 1}]}),
            vec![
                finding("/a/0", PathClass::Missing),
                finding("/b/0", PathClass::Added),
            ],
        ),
        (
            "null is not false",
            json!({"f": null}),
            json!({"f": false}),
            vec![finding("/f", PathClass::Changed)],
        ),
    ];

    for (name, input, output, expected) in rows {
        let outcome = fidelity(&input, &output, &[]);

        assert_eq!(outcome.findings, expected, "row {name}");
        assert!(!outcome.truncated, "row {name}");
    }
}

fn system_scalar_rewrite() -> DeclaredEdit {
    DeclaredEdit::scalar_rewrite(EditSite::Cloak, "/system")
        .unwrap_or_else(|e| panic!("scalar rewrite at /system refused: {e}"))
}

#[test]
fn scalar_rewrite_explains_a_changed_scalar_client_value() {
    let rows: [(&str, Value, Value); 2] = [
        (
            "string to array",
            json!({"system": "be brief", "model": "m"}),
            json!({"system": [{"type": "text", "text": "be brief"}], "model": "m"}),
        ),
        (
            "string to string",
            json!({"system": "be brief", "model": "m"}),
            json!({"system": "prefix be brief", "model": "m"}),
        ),
    ];

    for (name, input, output) in rows {
        let undeclared = fidelity(&input, &output, &[]);
        let declared = fidelity(&input, &output, &[system_scalar_rewrite()]);

        assert_eq!(
            undeclared.findings,
            [finding("/system", PathClass::Changed)],
            "row {name} undeclared"
        );
        assert_eq!(declared.findings, [], "row {name} declared");
        assert!(!declared.truncated, "row {name}");
    }
}

#[test]
fn scalar_rewrite_leaves_every_non_scalar_difference_reported() {
    let rows: [(&str, Value, Value, Vec<Finding>); 5] = [
        (
            "array client with a nested change",
            json!({"system": [{"type": "text", "text": "a"}]}),
            json!({"system": [{"type": "text", "text": "b"}]}),
            vec![finding("/system/0/text", PathClass::Changed)],
        ),
        (
            "array client replaced by a string",
            json!({"system": [{"type": "text", "text": "a"}]}),
            json!({"system": "a"}),
            vec![finding("/system", PathClass::Changed)],
        ),
        (
            "missing system",
            json!({"system": "a", "model": "m"}),
            json!({"model": "m"}),
            vec![finding("/system", PathClass::Missing)],
        ),
        (
            "added system",
            json!({"model": "m"}),
            json!({"system": "a", "model": "m"}),
            vec![finding("/system", PathClass::Added)],
        ),
        (
            "object client replaced by a string",
            json!({"system": {"text": "a"}}),
            json!({"system": "a"}),
            vec![finding("/system", PathClass::Changed)],
        ),
    ];

    for (name, input, output, expected) in rows {
        let outcome = fidelity(&input, &output, &[system_scalar_rewrite()]);

        assert_eq!(outcome.findings, expected, "row {name}");
    }
}

#[test]
fn scalar_rewrite_matches_only_its_own_path() {
    let rows: [(&str, &'static str, Value, Value, Vec<Finding>); 3] = [
        (
            "deeper scalar under the declared path",
            "/system",
            json!({"system": [{"type": "text", "text": "a"}]}),
            json!({"system": [{"type": "text", "text": "b"}]}),
            vec![finding("/system/0/text", PathClass::Changed)],
        ),
        (
            "wildcard declaration over a scalar element",
            "/system/*",
            json!({"system": ["a", "b"]}),
            json!({"system": ["x", "b"]}),
            vec![],
        ),
        (
            "wildcard declaration over an array element",
            "/system/*",
            json!({"system": [["a"], "b"]}),
            json!({"system": ["a", "b"]}),
            vec![finding("/system/0", PathClass::Changed)],
        ),
    ];

    for (name, pattern, input, output, expected) in rows {
        let declared = DeclaredEdit::scalar_rewrite(EditSite::Cloak, pattern)
            .unwrap_or_else(|e| panic!("row {name}: {e}"));

        let outcome = fidelity(&input, &output, &[declared]);

        assert_eq!(outcome.findings, expected, "row {name}");
    }
}

#[test]
fn a_text_declared_as_a_user_message_is_explained_only_in_that_form() {
    let message = |text: &str| {
        json!([{"type": "message", "role": "user",
                "content": [{"type": "input_text", "text": text}]}])
    };
    let changed = |path: &str| vec![finding(path, PathClass::Changed)];
    let body = |value: Value| json!({"input": value});
    let rows = [
        (
            "its message",
            "/input",
            body(json!("a")),
            body(message("a")),
            vec![],
        ),
        (
            "other text",
            "/input",
            body(json!("a")),
            body(message("b")),
            changed("/input"),
        ),
        (
            "another scalar",
            "/input",
            body(json!("a")),
            body(json!("b")),
            changed("/input"),
        ),
        (
            "null client value",
            "/input",
            body(json!(null)),
            body(message("a")),
            changed("/input"),
        ),
        (
            "lost",
            "/input",
            body(json!("a")),
            json!({}),
            vec![finding("/input", PathClass::Missing)],
        ),
        (
            "by pattern",
            "/input/*",
            body(json!(["a", "b"])),
            body(json!([message("a"), message("c")])),
            changed("/input/1"),
        ),
    ];

    for (name, pattern, input, output, expected) in rows {
        let declared = DeclaredEdit::text_to_user_message(EditSite::Cloak, pattern)
            .unwrap_or_else(|e| panic!("row {name}: {e}"));

        let outcome = fidelity(&input, &output, &[declared]);

        assert_eq!(outcome.findings, expected, "row {name}");
    }
}

#[test]
fn scalar_rewrite_lookup_is_charged_to_the_node_budget() {
    let input = json!({"system": "a"});
    let output = json!({"system": "b"});
    let rows: [(&str, &'static str); 2] = [("concrete", "/other"), ("wildcard", "/*")];

    for (name, pattern) in rows {
        let declared = [DeclaredEdit::scalar_rewrite(EditSite::Cloak, pattern)
            .unwrap_or_else(|e| panic!("row {name}: {e}"))];
        let mut plain = Walker::new(&[]);
        let mut walker = Walker::new(&declared);

        plain.compare(&input, &output, &WirePath::root(), 0);
        walker.compare(&input, &output, &WirePath::root(), 0);

        assert_eq!(walker.findings.len(), 1, "row {name}");
        assert!(
            walker.visited > plain.visited + declared.len(),
            "row {name}: visited {} undeclared {}",
            walker.visited,
            plain.visited
        );
    }
}

#[test]
fn array_shift_after_an_undeclared_removal_is_one_missing_element() {
    let input = json!({"t": ["a", "b", "c", "d"]});
    let output = json!({"t": ["a", "c", "d"]});

    let outcome = fidelity(&input, &output, &[]);

    assert_eq!(outcome.findings, [finding("/t/1", PathClass::Missing)]);
}

/// One fixture per class, each producing exactly one finding at `/b` or
/// `/b/0`.
fn class_fixtures() -> [(PathClass, &'static str, Value, Value); 4] {
    [
        (
            PathClass::Missing,
            "/b",
            json!({"a": 1, "b": 2}),
            json!({"a": 1}),
        ),
        (
            PathClass::Added,
            "/b",
            json!({"a": 1}),
            json!({"a": 1, "b": 2}),
        ),
        (PathClass::Changed, "/b", json!({"b": 1}), json!({"b": 2})),
        (
            PathClass::Moved,
            "/b/0",
            json!({"b": [1, 2, 3]}),
            json!({"b": [2, 3, 1]}),
        ),
    ]
}

const fn kind_for(class: PathClass) -> EditKind {
    match class {
        PathClass::Missing => EditKind::Remove,
        PathClass::Added => EditKind::Add,
        PathClass::Changed => EditKind::Rewrite,
        _ => EditKind::Relocate,
    }
}

#[test]
fn fixtures_each_produce_their_one_finding() {
    for (class, pointer, input, output) in class_fixtures() {
        let outcome = fidelity(&input, &output, &[]);

        assert_eq!(
            outcome.findings,
            [finding(pointer, class)],
            "fixture {}",
            class.label()
        );
    }
}

#[test]
fn declared_edit_suppresses_its_own_class_at_a_matching_pattern() {
    for (class, pointer, input, output) in class_fixtures() {
        let declared = [edit(pointer, kind_for(class))];

        let outcome = fidelity(&input, &output, &declared);

        assert_eq!(outcome.findings, [], "fixture {}", class.label());
    }
}

#[test]
fn declared_edit_suppresses_nothing_at_a_non_matching_path() {
    for (class, pointer, input, output) in class_fixtures() {
        let declared = [
            edit("/other", kind_for(class)),
            edit("/b/9", kind_for(class)),
        ];

        let outcome = fidelity(&input, &output, &declared);

        assert_eq!(
            outcome.findings,
            [finding(pointer, class)],
            "fixture {}",
            class.label()
        );
    }
}

#[test]
fn declared_edit_of_another_kind_leaves_the_difference_detected() {
    for (class, pointer, input, output) in class_fixtures() {
        for kind in EditKind::ALL.into_iter().filter(|k| *k != kind_for(class)) {
            let declared = [edit(pointer, kind)];

            let outcome = fidelity(&input, &output, &declared);

            assert!(
                !outcome.findings.is_empty(),
                "fixture {} with {}",
                class.label(),
                kind.label()
            );
        }
    }
}

#[test]
fn wildcard_pattern_suppresses_every_matching_element() {
    let input = json!({"t": [{"id": "a"}, {"id": "b"}]});
    let output = json!({"t": [{"id": "x"}, {"id": "y"}]});
    let declared = [edit("/t/*/id", EditKind::Rewrite)];

    let outcome = fidelity(&input, &output, &declared);

    assert_eq!(outcome.findings, []);
}

#[test]
fn declared_middle_remove_explains_the_shift_of_later_elements() {
    let rows: [(&str, Value, Value, Vec<Finding>); 3] = [
        (
            "removal alone",
            json!({"tools": ["a", "b", "c", "d"]}),
            json!({"tools": ["a", "c", "d"]}),
            vec![],
        ),
        (
            "later element changed",
            json!({"tools": [{"n": "a"}, {"n": "b"}, {"n": "c"}]}),
            json!({"tools": [{"n": "a"}, {"n": "c2"}]}),
            vec![finding("/tools/2/n", PathClass::Changed)],
        ),
        (
            "removed element also kept",
            json!({"tools": ["a", "b", "c"]}),
            json!({"tools": ["a", "b", "c"]}),
            vec![finding("/tools/1", PathClass::Added)],
        ),
    ];
    let declared = [edit("/tools/1", EditKind::Remove)];

    for (name, input, output, expected) in rows {
        let outcome = fidelity(&input, &output, &declared);

        assert_eq!(outcome.findings, expected, "row {name}");
    }
}

#[test]
fn undeclared_middle_remove_misattributes_a_later_change() {
    let input = json!({"tools": [{"n": "a"}, {"n": "b"}, {"n": "c"}]});
    let output = json!({"tools": [{"n": "a"}, {"n": "c2"}]});

    let outcome = fidelity(&input, &output, &[]);

    assert_eq!(
        outcome.findings,
        [
            finding("/tools/1/n", PathClass::Changed),
            finding("/tools/2", PathClass::Missing),
        ]
    );
}

#[test]
fn declared_add_explains_the_shift_of_later_elements() {
    let input = json!({"tools": ["a", "c", "d"]});
    let output = json!({"tools": ["a", "b", "c", "d"]});
    let declared = [edit("/tools/1", EditKind::Add)];

    let outcome = fidelity(&input, &output, &declared);

    assert_eq!(outcome.findings, []);
}

#[test]
fn relocate_pairs_the_two_ends_of_a_cross_parent_move() {
    let rows: [(&str, Value, Value, &'static str, Vec<Finding>); 4] = [
        (
            "declared at the source",
            json!({"a": {"k": 1}}),
            json!({"b": {"k": 1}}),
            "/a",
            vec![],
        ),
        (
            "declared at the destination",
            json!({"a": {"k": 1}}),
            json!({"b": {"k": 1}}),
            "/b",
            vec![],
        ),
        (
            "value changed on the way",
            json!({"a": {"k": 1}}),
            json!({"b": {"k": 2}}),
            "/a",
            vec![
                finding("/a", PathClass::Missing),
                finding("/b", PathClass::Added),
            ],
        ),
        (
            "nothing arrived",
            json!({"a": {"k": 1}}),
            json!({}),
            "/a",
            vec![finding("/a", PathClass::Missing)],
        ),
    ];

    for (name, input, output, pattern, expected) in rows {
        let declared = [edit(pattern, EditKind::Relocate)];

        let outcome = fidelity(&input, &output, &declared);

        assert_eq!(outcome.findings, expected, "row {name}");
    }
}

#[test]
fn translation_reports_only_unconsumed_top_level_extras() {
    let extras = json!({"consumed": {"n": 1}, "dropped": true});
    let egress = json!({"model": "m", "consumed": {"n": 2, "other": 3}});

    let outcome = diff(&extras, &egress, LaneClass::Translation, &[]);

    assert_eq!(
        outcome.findings,
        [finding("/dropped", PathClass::TranslationUnconsumed)]
    );
    assert!(!outcome.truncated);
}

#[test]
fn translation_tolerates_non_object_bodies() {
    let rows: [(&str, Value, Value, Vec<Finding>); 3] = [
        ("scalar extras", json!(1), json!({"a": 1}), vec![]),
        (
            "array egress",
            json!({"a": 1}),
            json!([1]),
            vec![finding("/a", PathClass::TranslationUnconsumed)],
        ),
        ("null both", Value::Null, Value::Null, vec![]),
    ];

    for (name, extras, egress, expected) in rows {
        let outcome = diff(&extras, &egress, LaneClass::Translation, &[]);

        assert_eq!(outcome.findings, expected, "row {name}");
    }
}

#[test]
fn translation_counts_a_key_carried_in_the_converse_field_bag_as_consumed() {
    let unconsumed = || vec![finding("/thinking", PathClass::TranslationUnconsumed)];
    let rows: [(&str, Value, Vec<Finding>); 6] = [
        ("top level", json!({"thinking": 1}), vec![]),
        (
            "field bag",
            json!({"additionalModelRequestFields": {"thinking": 1}}),
            vec![],
        ),
        (
            "absent from both",
            json!({"additionalModelRequestFields": {"other": 1}}),
            unconsumed(),
        ),
        (
            "nested below the field bag",
            json!({"additionalModelRequestFields": {"inner": {"thinking": 1}}}),
            unconsumed(),
        ),
        (
            "non-object field bag",
            json!({"additionalModelRequestFields": ["thinking"]}),
            unconsumed(),
        ),
        (
            "field bag under another key",
            json!({"inner": {"additionalModelRequestFields": {"thinking": 1}}}),
            unconsumed(),
        ),
    ];
    let extras = json!({"thinking": {"type": "enabled"}});

    for (name, egress, expected) in rows {
        let outcome = diff(&extras, &egress, LaneClass::Translation, &[]);

        assert_eq!(outcome.findings, expected, "row {name}");
    }
}

#[test]
fn declared_remove_explains_an_unconsumed_translation_key() {
    let extras = json!({"dropped": true, "kept": 1});
    let egress = json!({"model": "m", "kept": 1});

    let outcome = diff(
        &extras,
        &egress,
        LaneClass::Translation,
        &[edit("/dropped", EditKind::Remove)],
    );

    assert_eq!(outcome.findings, []);
}

#[test]
fn only_a_remove_explains_an_unconsumed_translation_key() {
    let extras = json!({"dropped": true});
    let egress = json!({"model": "m"});

    for kind in EditKind::ALL.into_iter().filter(|k| *k != EditKind::Remove) {
        let outcome = diff(
            &extras,
            &egress,
            LaneClass::Translation,
            &[edit("/dropped", kind)],
        );

        assert_eq!(
            outcome.findings,
            [finding("/dropped", PathClass::TranslationUnconsumed)],
            "kind {}",
            kind.label()
        );
    }
}

#[test]
fn non_object_roots_compare_without_panic() {
    let rows: [(&str, Value, Value, Vec<Finding>); 5] = [
        ("null roots", Value::Null, Value::Null, vec![]),
        (
            "scalar roots differ",
            json!("1"),
            json!(1),
            vec![finding("", PathClass::Changed)],
        ),
        ("array roots equal", json!([1, 2]), json!([1, 2.0]), vec![]),
        (
            "array vs object root",
            json!([1]),
            json!({"a": 1}),
            vec![finding("", PathClass::Changed)],
        ),
        (
            "empty arrays",
            json!([]),
            json!([1]),
            vec![finding("/0", PathClass::Added)],
        ),
    ];

    for (name, input, output, expected) in rows {
        let outcome = fidelity(&input, &output, &[]);

        assert_eq!(outcome.findings, expected, "row {name}");
        assert!(!outcome.truncated, "row {name}");
    }
}

#[test]
fn deep_nesting_stops_at_the_depth_cap() {
    let input = nested(100_000);
    let output = nested(100_000);

    let outcome = fidelity(&input, &output, &[]);

    assert!(outcome.truncated);
    dismantle(input);
    dismantle(output);
}

#[test]
fn nesting_at_the_depth_cap_is_compared_fully() {
    let input = nested(MAX_DIFF_DEPTH);
    let output = nested(MAX_DIFF_DEPTH);

    let outcome = fidelity(&input, &output, &[]);

    assert_eq!(outcome, DiffOutcome::default());
}

#[test]
fn node_budget_truncates_a_huge_array() {
    let rows = [
        ("over the node cap", 300_000_usize),
        ("one million", 1_000_000),
    ];

    for (name, len) in rows {
        let input = Value::Array((0..len).map(|n| json!(n)).collect());
        let output = Value::Array((0..len).map(|n| json!(n)).collect());

        let outcome = fidelity(&input, &output, &[]);

        assert!(outcome.truncated, "row {name}");
    }
}

#[test]
fn node_budget_keeps_findings_found_before_it_stopped() {
    let mut items: Vec<Value> = (0..MAX_DIFF_NODES).map(|n| json!(n)).collect();
    let input = json!({"a": 1, "z": Value::Array(items.clone())});
    items.reverse();
    let output = json!({"a": 2, "z": Value::Array(items)});

    let outcome = fidelity(&input, &output, &[]);

    assert!(outcome.truncated);
    assert_eq!(
        outcome.findings.first(),
        Some(&finding("/a", PathClass::Changed))
    );
}

#[test]
fn array_under_the_node_cap_is_not_truncated() {
    let len = MAX_DIFF_NODES / 4;
    let input = Value::Array((0..len).map(|n| json!(n)).collect());
    let output = Value::Array((0..len).map(|n| json!(n)).collect());

    let outcome = fidelity(&input, &output, &[]);

    assert_eq!(outcome, DiffOutcome::default());
}

#[test]
fn unsafe_keys_surface_as_the_wildcard_segment() {
    let input = json!({"ok": {"bad key\n": 1, "caf\u{e9}": 2}});
    let output = json!({"ok": {}});

    let outcome = fidelity(&input, &output, &[]);

    let pointers: Vec<&str> = outcome.findings.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(pointers, ["/ok/*", "/ok/*"]);
}

#[test]
fn findings_come_out_in_a_deterministic_order() {
    let input = json!({"z": 1, "m": [3, 1, 2], "a": {"q": 1, "b": 2}, "k": "v"});
    let output = json!({"a": {"b": 3}, "m": [1, 2, 3], "z": "1", "n": 0});

    let first = fidelity(&input, &output, &[]);
    let second = fidelity(&input, &output, &[]);

    assert_eq!(first, second);
    assert_eq!(
        first.findings,
        [
            finding("/a/b", PathClass::Changed),
            finding("/a/q", PathClass::Missing),
            finding("/k", PathClass::Missing),
            finding("/m/0", PathClass::Moved),
            finding("/z", PathClass::Changed),
            finding("/n", PathClass::Added),
        ]
    );
}

#[test]
fn integer_and_float_compare_exactly_at_the_64_bit_boundaries() {
    let two_pow_53 = 9_007_199_254_740_992_u64;
    let rows: [(&str, Value, Value, bool); 9] = [
        (
            "2^53 vs its float",
            json!(two_pow_53),
            json!(9_007_199_254_740_992.0),
            true,
        ),
        (
            "2^53 + 1 vs the float 2^53",
            json!(two_pow_53 + 1),
            json!(9_007_199_254_740_992.0),
            false,
        ),
        (
            "u64::MAX vs its nearest float",
            json!(u64::MAX),
            json!(u64::MAX as f64),
            false,
        ),
        (
            "i64::MIN vs its float",
            json!(i64::MIN),
            json!(i64::MIN as f64),
            true,
        ),
        (
            "i64::MIN + 1 vs the float i64::MIN",
            json!(i64::MIN + 1),
            json!(i64::MIN as f64),
            false,
        ),
        ("negative zero vs zero", json!(-0.0), json!(0), true),
        ("zero vs negative zero", json!(0), json!(-0.0), true),
        ("integer vs fractional float", json!(2), json!(2.5), false),
        ("float vs float", json!(0.5), json!(0.5), true),
    ];

    for (name, input, output, equal) in rows {
        let outcome = fidelity(&json!({"n": input}), &json!({"n": output}), &[]);

        let expected = if equal {
            vec![]
        } else {
            vec![finding("/n", PathClass::Changed)]
        };
        assert_eq!(outcome.findings, expected, "row {name}");
    }
}

#[test]
fn array_work_stays_inside_the_node_budget() {
    let rows = [
        ("one huge pair", 1_000_000_usize, 1),
        ("many arrays each under the cap", 60_000, 8),
    ];

    for (name, len, count) in rows {
        let array = Value::Array((0..len).map(|n| json!(n)).collect());
        let body = Value::Object((0..count).map(|k| (k.to_string(), array.clone())).collect());
        let mut walker = Walker::new(&[]);

        walker.compare(&body, &body, &WirePath::root(), 0);

        assert!(walker.truncated, "row {name}");
        assert!(
            walker.visited <= MAX_DIFF_NODES && walker.collected <= MAX_DIFF_NODES,
            "row {name}: visited {} collected {}",
            walker.visited,
            walker.collected
        );
    }
}

#[test]
fn declaration_at_a_coarsened_ancestor_suppresses_nothing() {
    let deep_in = json!({"a": {"b": {"c": {"d": {"e": {"f": {"g": {"h": {"i": 1}}}}}}}}});
    let deep_out = json!({"a": {"b": {"c": {"d": {"e": {"f": {"g": {"h": {"i": 2}}}}}}}}});
    let wide = "k".repeat(32);
    let wide_chain = |leaf: i32| (0..8).fold(json!({"x": leaf}), |inner, _| json!({&wide: inner}));
    let long_in = wide_chain(1);
    let long_out = wide_chain(2);
    let long_ancestor: &'static str = Box::leak(format!("/{wide}").repeat(7).into_boxed_str());
    let rows: [(&str, Value, Value, &'static str, &str); 2] = [
        (
            "depth cap",
            deep_in,
            deep_out,
            "/a/b/c/d/e/f/g/h",
            "/a/b/c/d/e/f/g/h",
        ),
        (
            "length cap",
            long_in,
            long_out,
            long_ancestor,
            long_ancestor,
        ),
    ];

    for (name, input, output, pattern, rendered) in rows {
        let declared = [edit(pattern, EditKind::Rewrite)];

        let outcome = fidelity(&input, &output, &declared);

        let pointers: Vec<&str> = outcome.findings.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(pointers, [rendered], "row {name}");
        assert!(
            outcome.findings.iter().all(|f| f.path.is_coarsened()),
            "row {name}"
        );
    }
}

#[test]
fn wildcard_declaration_spares_safe_sibling_keys() {
    let input = json!({"x": {"unsafe key": 1, "safe": 1}});
    let output = json!({"x": {"unsafe key": 2, "safe": 2}});
    let rows: [(&str, Vec<DeclaredEdit>, Vec<Finding>); 2] = [
        (
            "undeclared",
            vec![],
            vec![
                finding("/x/safe", PathClass::Changed),
                finding("/x/*", PathClass::Changed),
            ],
        ),
        (
            "wildcard declared",
            vec![edit("/x/*", EditKind::Rewrite)],
            vec![finding("/x/safe", PathClass::Changed)],
        ),
    ];

    for (name, declared, expected) in rows {
        let outcome = fidelity(&input, &output, &declared);

        assert_eq!(outcome.findings, expected, "row {name}");
    }
}

/// `count` thinking blocks under `/messages/0/content`, all removed on the
/// way out.
fn stripped_blocks(count: usize) -> (Value, Value) {
    let blocks: Vec<Value> = (0..count)
        .map(|n| json!({"type": "thinking", "thinking": n}))
        .collect();
    (
        json!({"messages": [{"content": blocks}]}),
        json!({"messages": [{"content": []}]}),
    )
}

fn leaked(pattern: String) -> &'static str {
    Box::leak(pattern.into_boxed_str())
}

#[test]
fn concrete_declarations_cost_one_probe_per_element() {
    let count = 20_000;
    let (input, output) = stripped_blocks(count);
    let declared: Vec<DeclaredEdit> = (0..count)
        .map(|n| edit(leaked(format!("/messages/0/content/{n}")), EditKind::Remove))
        .collect();
    let mut walker = Walker::new(&declared);

    walker.compare(&input, &output, &WirePath::root(), 0);

    assert!(!walker.truncated);
    assert!(walker.findings.is_empty());
    assert!(
        walker.visited <= MAX_DIFF_NODES,
        "visited {}",
        walker.visited
    );
    assert!(
        walker.probes <= 2 * count,
        "{} register probes for {count} elements",
        walker.probes
    );
}

#[test]
fn wildcard_matching_is_charged_to_the_node_budget() {
    let count = 20_000;
    let (input, output) = stripped_blocks(count);
    let declared: Vec<DeclaredEdit> = (0..2_000)
        .map(|n| edit(leaked(format!("/messages/*/content/{n}")), EditKind::Remove))
        .collect();
    let mut walker = Walker::new(&declared);

    walker.compare(&input, &output, &WirePath::root(), 0);

    assert!(walker.truncated);
    assert!(
        walker.visited <= MAX_DIFF_NODES,
        "visited {}",
        walker.visited
    );
    assert!(
        walker.probes <= MAX_DIFF_NODES + count,
        "{} register probes",
        walker.probes
    );
}

#[test]
fn a_register_larger_than_the_budget_truncates_before_walking() {
    let declared: Vec<DeclaredEdit> = (0..=MAX_DIFF_NODES)
        .map(|n| edit(leaked(format!("/k/{n}")), EditKind::Remove))
        .collect();

    let outcome = fidelity(&json!({"a": 1}), &json!({"a": 2}), &declared);

    assert!(outcome.truncated);
    assert!(outcome.findings.is_empty());
}

/// Client bodies whose `system` holds nothing.
fn bodies_without_system() -> [(&'static str, Value); 4] {
    [
        ("absent", json!({"model": "m"})),
        ("null", json!({"model": "m", "system": null})),
        ("empty string", json!({"model": "m", "system": ""})),
        ("blank string", json!({"model": "m", "system": " \r\n"})),
    ]
}

#[test]
fn an_add_naming_an_element_explains_it_in_an_array_sent_where_the_client_sent_nothing() {
    let declared = [edit("/system/0", EditKind::Add)];
    let rows: [(&str, Value, Vec<Finding>); 3] = [
        ("the named element alone", json!(["line"]), vec![]),
        (
            "one element nobody declared",
            json!(["line", "extra"]),
            vec![finding("/system/1", PathClass::Added)],
        ),
        (
            "two elements nobody declared",
            json!(["line", {"text": "a"}, "b"]),
            vec![
                finding("/system/1", PathClass::Added),
                finding("/system/2", PathClass::Added),
            ],
        ),
    ];

    for (shape, input) in bodies_without_system() {
        for (name, system, expected) in &rows {
            let output = json!({"model": "m", "system": system});

            let outcome = fidelity(&input, &output, &declared);

            assert_eq!(&outcome.findings, expected, "row {shape}, {name}");
            assert!(!outcome.truncated, "row {shape}, {name}");
        }
    }
}

#[test]
fn an_array_sent_for_nothing_stays_one_difference_unless_an_add_names_its_element() {
    let rows: [(&str, Value, Vec<DeclaredEdit>); 9] = [
        ("nothing declared", json!(["line"]), vec![]),
        (
            "wildcard element below",
            json!([{"a b": 1}]),
            vec![edit("/system/*/*", EditKind::Add)],
        ),
        (
            "a member inside the element",
            json!([{"cache_control": 1}]),
            vec![edit("/system/0/cache_control", EditKind::Add)],
        ),
        (
            "an element of another array",
            json!(["line"]),
            vec![edit("/messages/0", EditKind::Add)],
        ),
        (
            "an element of an array inside",
            json!([["line"]]),
            vec![edit("/system/0/0", EditKind::Add)],
        ),
        (
            "a removed element",
            json!(["line"]),
            vec![edit("/system/0", EditKind::Remove)],
        ),
        (
            "a rewritten element",
            json!(["line"]),
            vec![edit("/system/0", EditKind::Rewrite)],
        ),
        (
            "an empty array",
            json!([]),
            vec![edit("/system/0", EditKind::Add)],
        ),
        (
            "a string",
            json!("line"),
            vec![edit("/system/0", EditKind::Add)],
        ),
    ];

    for (shape, input) in bodies_without_system() {
        let class = if shape == "absent" {
            PathClass::Added
        } else {
            PathClass::Changed
        };
        for (name, system, declared) in &rows {
            let output = json!({"model": "m", "system": system});

            let outcome = fidelity(&input, &output, declared);

            assert_eq!(
                outcome.findings,
                [finding("/system", class)],
                "row {shape}, {name}"
            );
        }
    }
}

#[test]
fn an_add_naming_an_element_explains_no_client_value_that_is_gone() {
    let rows: [(&str, Value, Finding); 5] = [
        (
            "text",
            json!("rules"),
            finding("/system", PathClass::Changed),
        ),
        (
            "object",
            json!({"text": "rules"}),
            finding("/system", PathClass::Changed),
        ),
        ("number", json!(0), finding("/system", PathClass::Changed)),
        ("bool", json!(false), finding("/system", PathClass::Changed)),
        (
            "array",
            json!(["rules"]),
            finding("/system/0", PathClass::Missing),
        ),
    ];
    let output = json!({"system": ["line"]});

    for (name, system, expected) in rows {
        let input = json!({"system": system});

        let outcome = fidelity(&input, &output, &[edit("/system/0", EditKind::Add)]);

        assert_eq!(outcome.findings, [expected], "row {name}");
    }
}

#[test]
fn a_wildcard_add_does_not_open_an_array_sent_for_nothing() {
    let output = json!({"messages": [{"content": ["line"]}]});

    for (name, input, class) in [
        ("absent", json!({"messages": [{}]}), PathClass::Added),
        (
            "null",
            json!({"messages": [{"content": null}]}),
            PathClass::Changed,
        ),
    ] {
        for (pattern, expected) in [
            (
                "/messages/0/content/*",
                vec![finding("/messages/0/content", class)],
            ),
            (
                "/messages/*/content/0",
                vec![finding("/messages/0/content", class)],
            ),
            ("/messages/0/content/0", vec![]),
        ] {
            let outcome = fidelity(&input, &output, &[edit(pattern, EditKind::Add)]);

            assert_eq!(outcome.findings, expected, "row {name}, {pattern}");
        }
    }
}

#[test]
fn an_edit_that_accounts_for_the_whole_array_still_does() {
    let absent = json!({"messages": [{}]});
    let null = json!({"messages": [{"content": null}]});
    let blank = json!({"messages": [{"content": ""}]});
    let output = json!({"messages": [{"content": ["a", "b"]}]});
    let scalar = DeclaredEdit::scalar_rewrite(EditSite::Cloak, "/messages/0/content")
        .unwrap_or_else(|e| panic!("refused: {e}"));
    let rows = [
        ("added", absent, edit("/messages/0/content", EditKind::Add)),
        (
            "rewritten",
            null.clone(),
            edit("/messages/0/content", EditKind::Rewrite),
        ),
        (
            "rewritten by pattern",
            null,
            edit("/messages/*/content", EditKind::Rewrite),
        ),
        ("scalar rewritten", blank, scalar),
    ];

    for (name, input, whole) in rows {
        let element = edit("/messages/0/content/0", EditKind::Add);

        let outcome = fidelity(&input, &output, &[element, whole]);

        assert_eq!(outcome.findings, [], "row {name}");
    }
}

#[test]
fn an_array_sent_for_nothing_is_charged_to_the_node_budget() {
    let output = json!({"system": Value::Array(vec![json!(0); MAX_DIFF_NODES])});
    let declared = [edit("/system/0", EditKind::Add)];

    for (name, input) in [("absent", json!({})), ("null", json!({"system": null}))] {
        let mut walker = Walker::new(&declared);

        walker.compare(&input, &output, &WirePath::root(), 0);

        assert!(walker.truncated, "row {name}");
        assert!(walker.visited <= MAX_DIFF_NODES, "row {name}");
        assert_eq!(walker.collected, 0, "row {name}");
    }
}
