use serde_json::{Value, json};

use crate::common::replay::json_diff::{
    DEFAULT_HEADER_ALLOW_SKIP, Divergence, DivergenceKind, Segment, assert_headers_equal,
    assert_json_equal_structural_verbose, diff_all,
};

// ---------- JSON ----------

#[test]
fn json_equal_passes_on_identical() {
    let v = json!({"a": 1, "b": [1, 2, 3]});
    assert!(assert_json_equal_structural_verbose(&v, &v, &[]).is_ok());
}

#[test]
fn json_equal_passes_on_object_key_reorder() {
    let a = json!({"a": 1, "b": 2});
    let e = json!({"b": 2, "a": 1});
    assert!(assert_json_equal_structural_verbose(&a, &e, &[]).is_ok());
}

#[test]
fn json_equal_fails_on_key_mismatch() {
    let a = json!({"a": 1});
    let e = json!({"b": 1});
    let err = assert_json_equal_structural_verbose(&a, &e, &[]).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("key mismatch"), "got: {msg}");
}

#[test]
fn json_equal_fails_on_value_mismatch() {
    let a = json!({"a": 1});
    let e = json!({"a": 2});
    let err = assert_json_equal_structural_verbose(&a, &e, &[]).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("value mismatch"), "got: {msg}");
    assert!(msg.contains("at a:"), "got: {msg}");
}

#[test]
fn json_equal_fails_on_array_order_mismatch() {
    let a = json!([1, 2, 3]);
    let e = json!([3, 2, 1]);
    let err = assert_json_equal_structural_verbose(&a, &e, &[]).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("value mismatch"), "got: {msg}");
}

#[test]
fn json_equal_skips_ignored_path() {
    let a = json!({"id": "abc", "data": 1});
    let e = json!({"id": "xyz", "data": 1});
    assert!(assert_json_equal_structural_verbose(&a, &e, &["id"]).is_ok());
}

#[test]
fn json_equal_skips_ignored_key_present_in_only_one_side() {
    // Per-provider body flip: actual carries an extra key (e.g.
    // `anthropic_beta` before the post-normalize strip) that the
    // captured outgoing body has lost. With the path ignored the
    // comparator must not flag the asymmetric membership.
    let a = json!({"model": "x", "anthropic_beta": ["foo"]});
    let e = json!({"model": "x"});
    assert!(assert_json_equal_structural_verbose(&a, &e, &["anthropic_beta"]).is_ok());

    let a = json!({"model": "x"});
    let e = json!({"model": "x", "stream": true});
    assert!(assert_json_equal_structural_verbose(&a, &e, &["stream"]).is_ok());
}

#[test]
fn json_equal_still_fails_on_unrelated_unique_key() {
    // Sanity: an ignored path must not silence ALL key mismatches.
    let a = json!({"model": "x", "extra": 1});
    let e = json!({"model": "x"});
    let err = assert_json_equal_structural_verbose(&a, &e, &["stream"]).unwrap_err();
    assert!(err.to_string().contains("key mismatch"), "got: {err}");
}

#[test]
fn json_equal_recurses_nested_structural() {
    let a = json!({"outer": {"inner": [{"x": 1}, {"x": 2}]}});
    let e = json!({"outer": {"inner": [{"x": 1}, {"x": 99}]}});
    let err = assert_json_equal_structural_verbose(&a, &e, &[]).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("outer.inner[1].x"), "got: {msg}");
}

#[test]
fn json_equal_fails_on_array_length_mismatch_naming_the_surplus_index() {
    let a = json!({"messages": [1, 2]});
    let e = json!({"messages": [1]});
    let err = assert_json_equal_structural_verbose(&a, &e, &[]).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("element mismatch"), "got: {msg}");
    assert!(msg.contains("messages[1]"), "got: {msg}");
}

#[test]
fn json_equal_reports_only_the_first_of_several_divergences() {
    let a = json!({"one": 1, "two": 2});
    let e = json!({"one": 9, "two": 8});
    let err = assert_json_equal_structural_verbose(&a, &e, &[]).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("at one:"), "got: {msg}");
    assert!(!msg.contains("at two:"), "got: {msg}");
}

// ---------- diff_all ----------

fn paths(divergences: &[Divergence]) -> Vec<&str> {
    divergences.iter().map(|d| d.path()).collect()
}

fn at<'a>(divergences: &'a [Divergence], path: &str) -> &'a Divergence {
    divergences
        .iter()
        .find(|d| d.path() == path)
        .unwrap_or_else(|| panic!("no divergence at {path}; got {:?}", paths(divergences)))
}

#[test]
fn diff_all_returns_empty_on_identical_values() {
    let v = json!({"model": "x", "messages": [{"role": "user"}]});

    let divergences = diff_all(&v, &v, &[]);

    assert!(divergences.is_empty(), "got: {divergences:?}");
}

#[test]
fn diff_all_returns_every_divergence_among_sibling_keys() {
    let a = json!({"one": 1, "two": 2, "three": 3, "same": 0});
    let e = json!({"one": 9, "two": 8, "three": 7, "same": 0});

    let divergences = diff_all(&a, &e, &[]);

    assert_eq!(divergences.len(), 3, "got: {divergences:?}");
    assert_eq!(paths(&divergences), vec!["one", "three", "two"]);
}

#[test]
fn diff_all_reports_divergences_past_a_first_key_mismatch() {
    // The first-mismatch comparator stopped at the `a` key-set
    // difference and never descended into `b`.
    let a = json!({"a": 1, "b": {"c": 1, "d": 2}});
    let e = json!({"b": {"c": 99, "d": 2}});

    let divergences = diff_all(&a, &e, &[]);

    assert_eq!(divergences.len(), 2, "got: {divergences:?}");
    assert_eq!(at(&divergences, "a").kind, DivergenceKind::Added);
    assert_eq!(at(&divergences, "b.c").kind, DivergenceKind::Changed);
}

#[test]
fn diff_all_reports_divergences_at_multiple_depths() {
    let a = json!({"top": 1, "mid": {"leaf": "a", "deep": {"x": 1}}});
    let e = json!({"top": 2, "mid": {"leaf": "b", "deep": {"x": 2}}});

    let divergences = diff_all(&a, &e, &[]);

    assert_eq!(divergences.len(), 3, "got: {divergences:?}");
    assert_eq!(
        paths(&divergences),
        vec!["mid.deep.x", "mid.leaf", "top"],
        "got: {divergences:?}"
    );
}

#[test]
fn diff_all_reports_every_array_element_divergence_with_indexed_paths() {
    let a = json!({"messages": [{"role": "user"}, {"role": "assistant"}]});
    let e = json!({"messages": [{"role": "system"}, {"role": "tool"}]});

    let divergences = diff_all(&a, &e, &[]);

    assert_eq!(divergences.len(), 2, "got: {divergences:?}");
    assert_eq!(
        paths(&divergences),
        vec!["messages[0].role", "messages[1].role"]
    );
    assert_eq!(
        at(&divergences, "messages[0].role").actual(),
        Some(&json!("user"))
    );
    assert_eq!(
        at(&divergences, "messages[0].role").expected(),
        Some(&json!("system"))
    );
}

#[test]
fn diff_all_reports_surplus_array_elements_without_hiding_element_divergences() {
    let a = json!({"messages": [{"role": "user"}, {"role": "assistant"}]});
    let e = json!({"messages": [{"role": "system"}]});

    let divergences = diff_all(&a, &e, &[]);

    assert_eq!(divergences.len(), 2, "got: {divergences:?}");
    assert_eq!(
        at(&divergences, "messages[0].role").kind,
        DivergenceKind::Changed
    );
    let surplus = at(&divergences, "messages[1]");
    assert_eq!(surplus.kind, DivergenceKind::Added);
    assert_eq!(surplus.actual(), Some(&json!({"role": "assistant"})));
    assert_eq!(surplus.expected(), None);
}

#[test]
fn diff_all_marks_a_missing_array_element_as_removed() {
    let a = json!([1]);
    let e = json!([1, 2]);

    let divergences = diff_all(&a, &e, &[]);

    assert_eq!(divergences.len(), 1, "got: {divergences:?}");
    let missing = at(&divergences, "[1]");
    assert_eq!(missing.kind, DivergenceKind::Removed);
    assert_eq!(missing.actual(), None);
    assert_eq!(missing.expected(), Some(&json!(2)));
}

#[test]
fn diff_all_orients_added_and_removed_to_the_side_that_has_the_key() {
    let a = json!({"only_actual": "from-actual"});
    let e = json!({"only_expected": "from-expected"});

    let divergences = diff_all(&a, &e, &[]);

    assert_eq!(divergences.len(), 2, "got: {divergences:?}");
    let added = at(&divergences, "only_actual");
    assert_eq!(added.kind, DivergenceKind::Added);
    assert_eq!(added.actual(), Some(&json!("from-actual")));
    assert_eq!(added.expected(), None);
    let removed = at(&divergences, "only_expected");
    assert_eq!(removed.kind, DivergenceKind::Removed);
    assert_eq!(removed.actual(), None);
    assert_eq!(removed.expected(), Some(&json!("from-expected")));
}

#[test]
fn diff_all_suppresses_an_ignored_path_but_keeps_its_siblings() {
    let a = json!({"id": "abc", "nested": {"drift": 1, "keep": 1}, "other": 1});
    let e = json!({"id": "xyz", "nested": {"drift": 2, "keep": 1}, "other": 2});

    // Positive control: without the ignore entries both drifting
    // paths are reported, so the suppression below is not vacuous.
    let unfiltered = diff_all(&a, &e, &[]);
    assert_eq!(
        paths(&unfiltered),
        vec!["id", "nested.drift", "other"],
        "got: {unfiltered:?}"
    );

    let filtered = diff_all(&a, &e, &["id", "nested.drift"]);

    assert_eq!(paths(&filtered), vec!["other"], "got: {filtered:?}");
}

#[test]
fn diff_all_ignores_a_key_present_on_only_one_side() {
    let a = json!({"model": "x", "anthropic_beta": ["foo"]});
    let e = json!({"model": "x"});

    // Positive control: the asymmetric key IS a divergence when the
    // path is not ignored.
    let unfiltered = diff_all(&a, &e, &[]);
    assert_eq!(paths(&unfiltered), vec!["anthropic_beta"]);
    assert_eq!(
        at(&unfiltered, "anthropic_beta").kind,
        DivergenceKind::Added
    );

    assert!(diff_all(&a, &e, &["anthropic_beta"]).is_empty());
}

#[test]
fn diff_all_orders_paths_by_traversal_not_by_global_sort() {
    // `-` (0x2D) precedes `.` (0x2E), so a global sort of the path
    // strings would put `a-b` first. Traversal order walks `a`'s
    // subtree before its sibling.
    let a = json!({"a": {"z": 1}, "a-b": 1});
    let e = json!({"a": {"z": 2}, "a-b": 2});

    let divergences = diff_all(&a, &e, &[]);

    assert_eq!(
        paths(&divergences),
        vec!["a.z", "a-b"],
        "got: {divergences:?}"
    );
}

#[test]
fn divergence_render_verbose_matches_the_comparator_failure_message() {
    let a = json!({"model": "x"});
    let e = json!({"model": "y"});
    let divergence = diff_all(&a, &e, &[]).remove(0);

    let rendered = divergence.render_verbose();

    assert_eq!(
        rendered,
        assert_json_equal_structural_verbose(&a, &e, &[])
            .unwrap_err()
            .to_string()
    );
}

#[test]
fn diff_all_ignores_an_indexed_array_element_path() {
    let a = json!({"messages": [{"role": "user"}, {"id": "req-1"}]});
    let e = json!({"messages": [{"role": "user"}, {"id": "req-2"}]});

    // Positive control: the element IS a divergence when its indexed
    // path is not ignored.
    let unfiltered = diff_all(&a, &e, &[]);
    assert_eq!(paths(&unfiltered), vec!["messages[1].id"]);

    assert!(diff_all(&a, &e, &["messages[1]"]).is_empty());
}

#[test]
fn diff_all_ignores_a_surplus_array_element_at_an_indexed_path() {
    // The old comparator returned on the length mismatch before any
    // per-index ignore could apply, so this branch is new behavior.
    let a = json!({"messages": [{"role": "user"}, {"role": "system"}]});
    let e = json!({"messages": [{"role": "user"}]});

    // Positive control: the surplus element IS a divergence when its
    // indexed path is not ignored.
    let unfiltered = diff_all(&a, &e, &[]);
    assert_eq!(paths(&unfiltered), vec!["messages[1]"]);
    assert_eq!(at(&unfiltered, "messages[1]").kind, DivergenceKind::Added);

    assert!(diff_all(&a, &e, &["messages[1]"]).is_empty());
}

/// A caller's normalization step: drop every `role:"system"` turn
/// from `.messages`, matching a capture whose system turns were all
/// lifted. The policy is resolved per request by
/// `resolve_system_turn_policy`
/// (`crates/routectl-providers/src/anthropic_api/request.rs`), and on a
/// lane that accepts an in-message system turn only the leading run is
/// lifted, so this removal is only the right normalization for a
/// capture with no later turn on the wire.
fn without_system_turns(body: &Value) -> Value {
    let mut out = body.clone();
    let kept: Vec<Value> = out["messages"]
        .as_array()
        .expect("fixture has a messages array")
        .iter()
        .filter(|m| m.get("role").and_then(Value::as_str) != Some("system"))
        .cloned()
        .collect();
    out["messages"] = Value::Array(kept);
    out
}

#[test]
fn diff_all_returns_empty_after_the_caller_normalizes_away_a_middle_removal() {
    // The system-turn lift removes turns from the MIDDLE of
    // `.messages`, so every later element shifts index. Pins the
    // normalize-then-diff seam: the caller applies its known
    // transform first, then diffs.
    let ingress = json!({
        "model": "m",
        "messages": [
            {"role": "user", "content": "one"},
            {"role": "system", "content": "lifted"},
            {"role": "assistant", "content": "two"},
            {"role": "system", "content": "also lifted"},
            {"role": "user", "content": "three"},
        ],
    });
    let outgoing = json!({
        "model": "m",
        "messages": [
            {"role": "user", "content": "one"},
            {"role": "assistant", "content": "two"},
            {"role": "user", "content": "three"},
        ],
    });

    // Positive control: diffed raw, the middle removal shifts every
    // surviving element and the divergence set is broad enough that
    // a per-index whitelist would cover the whole array.
    let raw = diff_all(&ingress, &outgoing, &[]);
    assert_eq!(
        paths(&raw),
        vec![
            "messages[1].content",
            "messages[1].role",
            "messages[2].content",
            "messages[2].role",
            "messages[3]",
            "messages[4]",
        ],
        "got: {raw:?}"
    );

    let normalized = diff_all(&without_system_turns(&ingress), &outgoing, &[]);

    assert!(normalized.is_empty(), "got: {normalized:?}");
}

#[test]
fn diff_all_reports_a_type_change_as_changed_on_the_container_path() {
    let a = json!({"content": "text"});
    let e = json!({"content": [{"type": "text"}]});

    let divergences = diff_all(&a, &e, &[]);

    assert_eq!(divergences.len(), 1, "got: {divergences:?}");
    assert_eq!(at(&divergences, "content").kind, DivergenceKind::Changed);
}

// ---------- Headers ----------

#[test]
fn headers_equal_passes_on_identical() {
    let a = vec![
        ("content-type".to_string(), "application/json".to_string()),
        ("x-extra".to_string(), "1".to_string()),
    ];
    let e = a.clone();
    assert!(assert_headers_equal(&a, &e, DEFAULT_HEADER_ALLOW_SKIP).is_ok());
}

#[test]
fn headers_equal_skips_allowlisted_value_drift() {
    let a = vec![
        ("authorization".to_string(), "Bearer abc-123".to_string()),
        ("content-type".to_string(), "application/json".to_string()),
    ];
    let e = vec![
        ("authorization".to_string(), "<REDACTED>".to_string()),
        ("content-type".to_string(), "application/json".to_string()),
    ];
    assert!(assert_headers_equal(&a, &e, DEFAULT_HEADER_ALLOW_SKIP).is_ok());
}

#[test]
fn headers_equal_uses_case_insensitive_name_match() {
    let a = vec![("Content-Type".to_string(), "application/json".to_string())];
    let e = vec![("content-type".to_string(), "application/json".to_string())];
    assert!(assert_headers_equal(&a, &e, DEFAULT_HEADER_ALLOW_SKIP).is_ok());
}

/// A value mismatch on a header outside the standard list: the name is a
/// placeholder with its length, each value its length, and no prefix of
/// either value prints.
#[test]
fn headers_equal_fails_on_a_custom_header_naming_neither_it_nor_a_value_prefix() {
    let a = vec![("x-HDRSENT-name".to_string(), "VALSENT-actual".to_string())];
    let e = vec![(
        "x-hdrsent-name".to_string(),
        "VALSENT-expected-1".to_string(),
    )];

    let msg = assert_headers_equal(&a, &e, DEFAULT_HEADER_ALLOW_SKIP)
        .unwrap_err()
        .to_string();

    assert_eq!(
        msg,
        "header value mismatch on <header>(len=14): actual=<value>(len=14), \
         expected=<value>(len=18)"
    );
}

/// One header-comparison row: its name, the actual and expected header
/// bags, and the exact failure message.
type HeaderRow = (
    &'static str,
    Vec<(String, String)>,
    Vec<(String, String)>,
    &'static str,
);

/// A standard header keeps its name, its value still prints by length
/// alone, and a one-sided custom header is a placeholder in both
/// directions. Each row's control is that the comparison still fails.
#[test]
fn header_failures_name_only_standard_headers_and_never_a_value() {
    let rows: Vec<HeaderRow> = vec![
        (
            "standard header value mismatch",
            vec![("Content-Type".into(), "VALSENT/json".into())],
            vec![("content-type".into(), "VALSENT/xml".into())],
            "header value mismatch on content-type: actual=<value>(len=12), \
             expected=<value>(len=11)",
        ),
        (
            "custom header only in actual",
            vec![("x-HDRSENT".into(), "1".into())],
            Vec::new(),
            "header <header>(len=9) present in actual, missing from expected",
        ),
        (
            "custom header only in expected",
            Vec::new(),
            vec![("x-HDRSENT".into(), "1".into())],
            "header <header>(len=9) present in expected, missing from actual",
        ),
        (
            "standard header only in expected",
            Vec::new(),
            vec![("anthropic-version".into(), "VALSENT".into())],
            "header anthropic-version present in expected, missing from actual",
        ),
    ];

    for (row, actual, expected, want) in rows {
        let msg = assert_headers_equal(&actual, &expected, DEFAULT_HEADER_ALLOW_SKIP)
            .expect_err(row)
            .to_string();

        assert_eq!(msg, want, "{row}");
        assert!(!msg.contains("SENT"), "{row}: leaked: {msg}");
    }
}

/// Two custom headers that render alike are still compared by their real
/// names: each one-sided header is its own failure, and equal values on
/// equal names pass.
#[test]
fn custom_header_names_that_render_alike_stay_distinct_in_the_comparison() {
    let a = vec![("x-aaaa".to_string(), "1".to_string())];
    let e = vec![("x-bbbb".to_string(), "1".to_string())];

    let msg = assert_headers_equal(&a, &e, DEFAULT_HEADER_ALLOW_SKIP)
        .unwrap_err()
        .to_string();

    assert_eq!(
        msg,
        "header <header>(len=6) present in actual, missing from expected"
    );
    assert!(assert_headers_equal(&a, &a, DEFAULT_HEADER_ALLOW_SKIP).is_ok());
}

#[test]
fn headers_equal_fails_when_present_in_one_side_only() {
    let a = vec![("x-custom".to_string(), "1".to_string())];
    let e: Vec<(String, String)> = Vec::new();
    let err = assert_headers_equal(&a, &e, DEFAULT_HEADER_ALLOW_SKIP).unwrap_err();
    assert!(err.to_string().contains("missing from expected"));
}

// ---------- structural location ----------

/// The walk records each step it took, so a key containing path
/// punctuation stays ONE key segment while the flattened `path` every
/// matcher keys on is unchanged.
#[test]
fn diff_all_records_structural_segments_beside_the_flat_path() {
    let a = json!({"messages": [{"a.b[0]": 1}]});
    let e = json!({"messages": [{"a.b[0]": 2}]});

    let divergence = diff_all(&a, &e, &[]).remove(0);

    assert_eq!(divergence.path(), "messages[0].a.b[0]");
    assert_eq!(
        divergence.segments(),
        &[
            Segment::Key("messages".to_string()),
            Segment::Index(0),
            Segment::Key("a.b[0]".to_string()),
        ]
    );
}

/// A divergence built from a bare path string has no walk behind it, so
/// its whole path is one key segment rather than a parse of the string.
#[test]
fn a_divergence_built_from_a_path_string_keeps_it_as_one_segment() {
    let divergence = Divergence::new("messages[0].role", DivergenceKind::Changed, None, None);

    assert_eq!(
        divergence.segments(),
        &[Segment::Key("messages[0].role".to_string())]
    );
    assert!(
        format!("{divergence:?}").contains("path: <key>"),
        "{divergence:?}"
    );
}

/// Equality is the flattened path, the kind and both sides. A walked
/// nested divergence records several segments where `Divergence::new`
/// records one, and the two are still equal; a different side is not.
#[test]
fn a_walked_divergence_equals_one_built_from_the_same_path_and_sides() {
    let walked = diff_all(
        &json!({"messages": [{"role": "user"}]}),
        &json!({"messages": [{"role": "assistant"}]}),
        &[],
    )
    .remove(0);
    let built = Divergence::new(
        "messages[0].role",
        DivergenceKind::Changed,
        Some(json!("user")),
        Some(json!("assistant")),
    );

    assert_ne!(walked.segments(), built.segments());
    assert_eq!(walked, built);
    assert_ne!(
        walked,
        Divergence::new(
            "messages[0].role",
            DivergenceKind::Changed,
            Some(json!("user")),
            Some(json!("tool")),
        )
    );
}
