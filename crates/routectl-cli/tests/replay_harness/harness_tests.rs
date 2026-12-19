use std::path::{Path, PathBuf};

use routectl_core::{Error, RefusalReason};
use serde_json::{Value, json};

use crate::common::replay::{
    harness::{
        CorpusCounts, DiagnosticOutcome, FixtureOutcome, ReplayTally, bounded_body_diff,
        driver_root, enrichment_skip_reason, error_class, json_error_class, load_private_corpus,
        local_root, private_root_label,
    },
    json_diff::{Segment, diff_all},
    loader, plant,
};

const SENTINEL: &str = "sentinel-captured-value-9d2b";
const ROOT_SENTINEL: &str = "ROOTSENT-home";

/// The two policies must not be able to collapse onto one directory.
#[test]
fn local_and_driver_roots_resolve_to_different_paths() {
    assert_ne!(local_root(), driver_root());
}

/// The live-box root keeps its pre-existing path, so no caller that
/// switched from the single root silently changed which corpus it
/// reads.
#[test]
fn local_root_is_the_pre_existing_captured_path() {
    let expected = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/captured");

    assert_eq!(local_root(), expected);
}

#[test]
fn both_roots_are_siblings_under_the_fixtures_dir() {
    let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");

    assert_eq!(local_root().parent(), Some(fixtures.as_path()));
    assert_eq!(driver_root().parent(), Some(fixtures.as_path()));
}

fn unusable_counts(outcome: &DiagnosticOutcome) -> CorpusCounts {
    match outcome {
        DiagnosticOutcome::Unusable(counts) => *counts,
        other => panic!("expected UNUSABLE, got {}", other.report("some_replay_all")),
    }
}

/// Loads `root` and records every fixture as skipped through the real
/// enrichment skip predicate.
fn tally_with_every_fixture_skipped(root: &Path) -> ReplayTally {
    let corpus = load_private_corpus(root).expect("planted root opens");
    let mut tally = ReplayTally::for_corpus(&corpus);
    for fixture in &corpus.fixtures {
        let reason = enrichment_skip_reason(fixture).expect("planted model skips");
        tally.record("test", fixture, Ok(FixtureOutcome::Skipped(reason)));
    }
    tally
}

/// A loaded synthetic fixture named `name`, as if walked on its own.
fn fixture_named(name: &str) -> loader::Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("planted");
    plant::plant_fixture(&dir);
    loader::Fixture {
        name: name.to_string(),
        ..loader::load_fixture(&dir).expect("a planted fixture loads")
    }
}

/// Plants fixtures on an enrichment-dependent model, so each one skips.
fn plant_skipping_fixtures(root: &Path, names: &[&str]) {
    for name in names {
        let dir = root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        let mut meta = plant::current_meta();
        meta["model"] = serde_json::json!("deepseek-chat");
        plant::write_required_files(&dir, &meta);
    }
}

#[test]
fn absent_private_root_is_unavailable() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("captured");

    let outcome: DiagnosticOutcome = load_private_corpus(&root).unwrap_err().into();

    assert_eq!(outcome.prefix(), "UNAVAILABLE");
    assert!(outcome.report("t").contains("is not present"));
}

#[test]
fn private_root_that_is_a_regular_file_is_unavailable() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("captured");
    std::fs::write(&root, b"not a directory").unwrap();

    let outcome: DiagnosticOutcome = load_private_corpus(&root).unwrap_err().into();

    assert_eq!(outcome.prefix(), "UNAVAILABLE");
    assert!(outcome.report("t").contains("is not a directory"));
}

/// An UNAVAILABLE line names the root by its last component, never by the
/// absolute path above it.
#[test]
fn an_unavailable_root_is_named_without_its_absolute_path() {
    let tmp = tempfile::tempdir().unwrap();
    let parent = tmp.path().join(ROOT_SENTINEL);
    let rows = [
        ("plain last component", parent.join("captured"), "captured"),
        (
            "last component outside the token grammar",
            parent.join("Captured Copy"),
            "<root>",
        ),
    ];

    for (row, root, label) in rows {
        let report = DiagnosticOutcome::from(load_private_corpus(&root).unwrap_err()).report("t");

        assert_eq!(
            report,
            format!("UNAVAILABLE: t: private corpus root {label} is not present"),
            "{row}"
        );
        assert!(!report.contains(ROOT_SENTINEL), "{row}: {report}");
    }
}

/// The real private root prints as its crate-relative path.
#[test]
fn the_local_root_label_is_crate_relative() {
    assert_eq!(private_root_label(&local_root()), "tests/fixtures/captured");
}

#[test]
fn empty_private_root_is_unusable() {
    let tmp = tempfile::tempdir().unwrap();

    let corpus = load_private_corpus(tmp.path()).expect("an empty directory opens");
    let outcome = ReplayTally::for_corpus(&corpus).outcome();

    assert_eq!(unusable_counts(&outcome), CorpusCounts::default());
}

#[test]
fn private_root_of_only_unloadable_entries_is_unusable() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("broken");
    plant::plant_fixture(&dir);
    std::fs::remove_file(dir.join(loader::META_JSON)).unwrap();

    let corpus = load_private_corpus(tmp.path()).expect("the root opens");
    let outcome = ReplayTally::for_corpus(&corpus).outcome();

    let counts = unusable_counts(&outcome);
    assert_eq!((counts.loaded, counts.unloadable), (0, 1));
}

/// An unloadable entry's logged line names the directory and the error
/// class, never the rejected `meta.json` value the serde text quotes.
#[test]
fn an_unloadable_entry_logs_its_class_and_not_the_rejected_value() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("5eed-0b1e");
    std::fs::create_dir_all(&dir).unwrap();
    let mut meta = plant::current_meta();
    meta["schema_version"] = serde_json::json!(SENTINEL);
    plant::write_required_files(&dir, &meta);
    let raw = loader::load_fixture(&dir)
        .expect_err("a mistyped schema_version does not load")
        .to_string();
    assert!(
        raw.contains(SENTINEL),
        "control: the raw error text quotes the value: {raw}"
    );

    let corpus = load_private_corpus(tmp.path()).expect("the root opens");

    assert_eq!(corpus.skip_lines.len(), 1, "{:?}", corpus.skip_lines);
    let line = &corpus.skip_lines[0];
    assert!(
        !line.contains(SENTINEL),
        "the rejected value leaked: {line}"
    );
    assert!(
        line.contains("`<fixture #1 len=9>`") && line.contains("json parse error in meta.json"),
        "the line names the directory position, the file and the class: {line}"
    );
    assert!(
        !line.contains("5eed-0b1e"),
        "the directory name leaked: {line}"
    );
}

/// Each routectl error variant [`error_class`] names renders as its class
/// alone, even though its Display quotes the message it was built with.
#[test]
fn error_class_never_renders_an_error_message() {
    let json_err = serde_json::from_str::<u32>(&format!("\"{SENTINEL}\"")).unwrap_err();
    let cases: Vec<(&str, Error, &str)> = vec![
        (
            "upstream",
            Error::upstream(SENTINEL, 429, SENTINEL),
            "upstream(status=429)",
        ),
        (
            "normalize-request",
            Error::normalize_request(SENTINEL, SENTINEL, RefusalReason::FieldType),
            "normalize-request(",
        ),
        (
            "normalize-response",
            Error::NormalizeResponse(SENTINEL.to_string(), SENTINEL.to_string()),
            "normalize-response",
        ),
        (
            "validation",
            Error::Validation(SENTINEL.to_string(), RefusalReason::SchemaDepth),
            "validation(",
        ),
        (
            "local-refusal",
            Error::LocalRefusal {
                provider: SENTINEL.to_string(),
                detail: SENTINEL.to_string(),
                reason: RefusalReason::ToolPairing,
            },
            "local-refusal(",
        ),
        (
            "streaming",
            Error::Streaming(SENTINEL.to_string()),
            "streaming",
        ),
        ("json", Error::Json(json_err), "json("),
        ("io", Error::Io(std::io::Error::other(SENTINEL)), "io"),
        ("other", Error::Config(SENTINEL.to_string()), "other"),
    ];

    for (row, err, expected_class) in cases {
        let display = err.to_string();
        assert!(
            display.contains(SENTINEL),
            "{row}: control: the Display quotes the message: {display}"
        );

        let class = error_class(&err);

        assert!(!class.contains(SENTINEL), "{row}: leaked: {class}");
        assert!(
            class.starts_with(expected_class),
            "{row}: expected `{expected_class}`, got `{class}`"
        );
    }
}

/// A JSON type error's class is its category and position, never the
/// rejected value the serde text quotes.
#[test]
fn json_error_class_never_renders_the_rejected_value() {
    let err = serde_json::from_str::<u32>(&format!("\"{SENTINEL}\"")).unwrap_err();
    assert!(
        err.to_string().contains(SENTINEL),
        "control: the Display quotes the value: {err}"
    );

    let class = json_error_class(&err);

    assert!(!class.contains(SENTINEL), "leaked: {class}");
    assert!(class.starts_with("json Data error at line 1"), "{class}");
}

#[test]
fn counts_are_absent_only_for_an_unavailable_outcome() {
    let counts = CorpusCounts {
        loaded: 3,
        asserted: 2,
        skipped: 1,
        ..CorpusCounts::default()
    };
    let unavailable = load_private_corpus(&tempfile::tempdir().unwrap().path().join("absent"))
        .expect_err("an absent root is unavailable");

    assert_eq!(DiagnosticOutcome::from(unavailable).counts(), None);
    for outcome in [
        DiagnosticOutcome::Unusable(counts),
        DiagnosticOutcome::Pass(counts),
        DiagnosticOutcome::Difference {
            counts,
            failures: vec!["f".to_string()],
        },
    ] {
        assert_eq!(outcome.counts(), Some(&counts), "{}", outcome.prefix());
    }
}

#[test]
fn corpus_with_every_fixture_skipped_is_unusable() {
    let tmp = tempfile::tempdir().unwrap();
    plant_skipping_fixtures(tmp.path(), &["a", "b"]);

    let outcome = tally_with_every_fixture_skipped(tmp.path()).outcome();

    let counts = unusable_counts(&outcome);
    assert_eq!((counts.loaded, counts.asserted, counts.skipped), (2, 0, 2));
}

#[test]
fn one_asserted_fixture_with_no_failure_passes() {
    let tmp = tempfile::tempdir().unwrap();
    plant_skipping_fixtures(tmp.path(), &["a"]);
    let mut tally = tally_with_every_fixture_skipped(tmp.path());

    tally.record("test", &fixture_named("c"), Ok(FixtureOutcome::Asserted));
    let outcome = tally.outcome();

    assert_eq!(
        outcome,
        DiagnosticOutcome::Pass(CorpusCounts {
            loaded: 1,
            unloadable: 0,
            asserted: 1,
            skipped: 1,
            failed: 0,
        })
    );
    outcome.conclude("some_replay_all");
}

/// A failure decides the outcome even when nothing was asserted.
#[test]
fn a_failed_fixture_is_a_difference() {
    let tmp = tempfile::tempdir().unwrap();
    plant_skipping_fixtures(tmp.path(), &["a"]);
    let mut tally = tally_with_every_fixture_skipped(tmp.path());

    tally.record("test", &fixture_named("b"), Err("mismatch at model".into()));
    let outcome = tally.outcome();

    let DiagnosticOutcome::Difference { counts, failures } = outcome else {
        panic!("expected DIFFERENCE");
    };
    assert_eq!((counts.asserted, counts.failed), (0, 1));
    assert_eq!(
        failures,
        vec!["fixture `<fixture len=1>`: mismatch at model".to_string()]
    );
}

#[test]
#[should_panic(expected = "UNAVAILABLE:")]
fn concluding_an_unavailable_outcome_panics_with_its_prefix() {
    let tmp = tempfile::tempdir().unwrap();
    let outcome: DiagnosticOutcome = load_private_corpus(&tmp.path().join("captured"))
        .unwrap_err()
        .into();

    outcome.conclude("some_replay_all");
}

#[test]
#[should_panic(expected = "UNUSABLE:")]
fn concluding_an_unusable_outcome_panics_with_its_prefix() {
    DiagnosticOutcome::classify(CorpusCounts::default(), Vec::new()).conclude("some_replay_all");
}

#[test]
#[should_panic(expected = "DIFFERENCE:")]
fn concluding_a_difference_outcome_panics_with_its_prefix() {
    let counts = CorpusCounts {
        loaded: 1,
        asserted: 1,
        ..CorpusCounts::default()
    };

    DiagnosticOutcome::classify(counts, vec!["fixture `a`: mismatch".into()])
        .conclude("some_replay_all");
}

#[test]
fn a_pass_report_is_one_count_line() {
    let counts = CorpusCounts {
        loaded: 3,
        unloadable: 1,
        asserted: 2,
        skipped: 1,
        failed: 0,
    };

    let report = DiagnosticOutcome::classify(counts, Vec::new()).report("some_replay_all");

    assert_eq!(
        report,
        "PASS: some_replay_all: loaded=3 unloadable=1 asserted=2 skipped=1 failed=0"
    );
}

// ---------- bounded divergence reporting ----------

/// Every sentinel below marks captured content: none may reach any
/// rendering of a divergence.
const KEY_SENTINEL: &str = "KEYSENT";
const VALUE_SENTINEL: &str = "VALSENT";
const DIGIT_SENTINEL: &str = "7301552";

/// The renderings a contributor can see for one pair of bodies: the bounded
/// summary, each divergence's `Debug` and its segments' `Debug`, and the
/// panic message a failing
/// private diagnostic ends in.
fn every_rendering(actual: &Value, expected: &Value) -> Vec<String> {
    let summary = bounded_body_diff(actual, expected, &[]).expect("the pair must diverge");
    let divergences = diff_all(actual, expected, &[]);
    let mut out: Vec<String> = divergences.iter().map(|d| format!("{d:?}")).collect();
    out.extend(divergences.iter().map(|d| format!("{:?}", d.segments())));
    out.push(panic_message_of(&summary));
    out.push(summary);
    out
}

/// The text `DiagnosticOutcome::conclude` panics with when a fixture fails
/// with `summary`.
fn panic_message_of(summary: &str) -> String {
    let counts = CorpusCounts {
        loaded: 1,
        asserted: 1,
        failed: 1,
        ..CorpusCounts::default()
    };
    let outcome = DiagnosticOutcome::classify(counts, vec![format!("fixture `a`: {summary}")]);
    let payload = std::panic::catch_unwind(|| outcome.conclude("some_replay_all"))
        .expect_err("a DIFFERENCE outcome panics");
    payload
        .downcast_ref::<String>()
        .cloned()
        .expect("the panic payload is the formatted report")
}

/// Hostile synthetic pairs: custom keys (also spelled like recognized paths
/// or carrying terminal control characters), model / tool / id values,
/// numbers, and recognized values nested in free-form data. Each row names
/// what it must conceal and the location and shape it must still report.
#[test]
fn bounded_reporting_conceals_captured_names_and_values() {
    let esc_key = format!("\u{1b}]0;{KEY_SENTINEL}\u{7}\r\0");
    let esc_value = format!("\u{1b}[31m{VALUE_SENTINEL}\r\0\u{7}");
    let rows: Vec<(&str, Value, Value, Vec<&str>, &str)> = vec![
        (
            "custom top-level key",
            json!({"KEYSENT-a": "VALSENT-1"}),
            json!({"KEYSENT-a": "VALSENT-22"}),
            vec![KEY_SENTINEL, VALUE_SENTINEL],
            "value mismatch at <key>: actual=string(len=9), expected=string(len=10)",
        ),
        (
            "key spelled like a recognized path",
            json!({"messages[0].role": "user"}),
            json!({"messages[0].role": "assistant"}),
            vec!["\"user\"", "\"assistant\"", "messages[0].role"],
            "value mismatch at <key>: actual=string(len=4), expected=string(len=9)",
        ),
        (
            "key with a dot holding a recognized leaf name",
            json!({"a.role": "user"}),
            json!({"a.role": "tool"}),
            vec!["\"user\"", "\"tool\"", "a.role"],
            "value mismatch at <key>: actual=string(len=4), expected=string(len=4)",
        ),
        (
            "key carrying control characters",
            json!({esc_key.clone(): 1}),
            json!({esc_key.clone(): 2}),
            vec![KEY_SENTINEL, "\u{1b}", "\r", "\0", "\u{7}"],
            "value mismatch at <key>: actual=number, expected=number",
        ),
        (
            "control characters in an unlisted value at a recognized key",
            json!({"messages": [{"role": esc_value.clone()}]}),
            json!({"messages": [{"role": "user"}]}),
            vec![VALUE_SENTINEL, "\u{1b}", "\r", "\0", "\u{7}"],
            "value mismatch at messages[0].role: actual=string(len=15), expected=string(len=4, \"user\")",
        ),
        (
            "model name",
            json!({"model": "VALSENT-model"}),
            json!({"model": "VALSENT-model-2"}),
            vec![VALUE_SENTINEL],
            "value mismatch at model: actual=string(len=13), expected=string(len=15)",
        ),
        (
            "tool name and schema property under a recognized declaration",
            json!({"tools": [{"name": "VALSENT-tool", "input_schema": {"properties": {"KEYSENT-p": {"type": "text"}}}}]}),
            json!({"tools": [{"name": "VALSENT-tool2", "input_schema": {"properties": {"KEYSENT-p": {"type": "image"}}}}]}),
            vec![
                KEY_SENTINEL,
                VALUE_SENTINEL,
                "properties",
                "\"text\"",
                "\"image\"",
            ],
            "value mismatch at tools[0].input_schema.<key>.<key>.<key>: actual=string(len=4), expected=string(len=5)",
        ),
        (
            "content-part id and tool input",
            json!({"messages": [{"content": [{"type": "tool_use", "id": "VALSENT-id", "input": {"KEYSENT-arg": "VALSENT-a"}}]}]}),
            json!({"messages": [{"content": [{"type": "tool_use", "id": "VALSENT-id2", "input": {"KEYSENT-arg": "VALSENT-bb"}}]}]}),
            vec![KEY_SENTINEL, VALUE_SENTINEL],
            "value mismatch at messages[0].content[0].id: actual=string(len=10), expected=string(len=11)",
        ),
        (
            "account number under metadata",
            json!({"metadata": {"KEYSENT-acct": 7_301_552_918_u64}}),
            json!({"metadata": {"KEYSENT-acct": 7_301_552_919_u64}}),
            vec![KEY_SENTINEL, DIGIT_SENTINEL],
            "value mismatch at metadata.<key>: actual=number, expected=number",
        ),
        (
            "object side names only recognized keys",
            json!({"messages": [{"role": "user", "KEYSENT-x": "VALSENT-x", "content": "VALSENT-c"}]}),
            json!({"messages": []}),
            vec![KEY_SENTINEL, VALUE_SENTINEL, "\"user\""],
            "element mismatch at messages[0]: present in actual only, actual=object(keys=3, [content, role], unrecognized=1)",
        ),
    ];

    assert_eq!(
        format!(
            "{:?}",
            [Segment::Key(format!("{KEY_SENTINEL}-a")), Segment::Index(3)]
        ),
        "[Key(len=9), Index(3)]"
    );
    for (row, actual, expected, forbidden, shown) in rows {
        let renderings = every_rendering(&actual, &expected);

        for rendering in &renderings {
            for needle in &forbidden {
                assert!(
                    !rendering.contains(needle),
                    "row `{row}`: `{}` leaked: {rendering:?}",
                    needle.escape_default()
                );
            }
        }
        let summary = renderings.last().expect("the summary is rendered");
        assert!(
            summary.contains(shown),
            "row `{row}`: the location and shape must survive: {summary:?}"
        );
    }
}

/// Each recognized protocol value prints at its own position, and the same
/// key and value placed in free-form data (under a custom key, inside tool
/// input, inside metadata, inside a schema) or on an identifier field does
/// not. Pairs one shown row with its concealed counterparts.
#[test]
fn recognized_protocol_values_print_only_in_their_own_position() {
    let shown: Vec<(&str, Value, Value, &str)> = vec![
        (
            "message role",
            json!({"messages": [{"role": "user"}]}),
            json!({"messages": [{"role": "assistant"}]}),
            "messages[0].role: actual=string(len=4, \"user\"), expected=string(len=9, \"assistant\")",
        ),
        (
            "content-part type",
            json!({"messages": [{"content": [{"type": "text"}]}]}),
            json!({"messages": [{"content": [{"type": "image"}]}]}),
            "messages[0].content[0].type: actual=string(len=4, \"text\"), expected=string(len=5, \"image\")",
        ),
        (
            "stop reason",
            json!({"stop_reason": "end_turn"}),
            json!({"stop_reason": "max_tokens"}),
            "stop_reason: actual=string(len=8, \"end_turn\"), expected=string(len=10, \"max_tokens\")",
        ),
        (
            "finish reason",
            json!({"choices": [{"finish_reason": "stop"}]}),
            json!({"choices": [{"finish_reason": "length"}]}),
            "choices[0].finish_reason: actual=string(len=4, \"stop\"), expected=string(len=6, \"length\")",
        ),
        (
            "stream flag",
            json!({"stream": true}),
            json!({"stream": false}),
            "stream: actual=bool(true), expected=bool(false)",
        ),
    ];
    for (row, actual, expected, needle) in shown {
        let summary = bounded_body_diff(&actual, &expected, &[]).expect("the pair diverges");
        assert!(
            summary.contains(needle),
            "row `{row}`: a recognized value must print: {summary}"
        );
    }

    let concealed: Vec<(&str, Value, Value, &str)> = vec![
        (
            "role under a custom key",
            json!({"KEYSENT": {"role": "user"}}),
            json!({"KEYSENT": {"role": "assistant"}}),
            "<key>.<key>: actual=string(len=4), expected=string(len=9)",
        ),
        (
            "role inside metadata",
            json!({"metadata": {"role": "user"}}),
            json!({"metadata": {"role": "assistant"}}),
            "metadata.<key>: actual=string(len=4), expected=string(len=9)",
        ),
        (
            "role value on a name field",
            json!({"messages": [{"name": "user"}]}),
            json!({"messages": [{"name": "assistant"}]}),
            "messages[0].name: actual=string(len=4), expected=string(len=9)",
        ),
        (
            "type inside tool input",
            json!({"messages": [{"content": [{"input": {"type": "text"}}]}]}),
            json!({"messages": [{"content": [{"input": {"type": "image"}}]}]}),
            "messages[0].content[0].input.<key>: actual=string(len=4), expected=string(len=5)",
        ),
        (
            "type inside Chat Completions tool arguments object",
            json!({"messages": [{"tool_calls": [{"function": {"arguments": {"type": "text"}}}]}]}),
            json!({"messages": [{"tool_calls": [{"function": {"arguments": {"type": "image"}}}]}]}),
            "messages[0].tool_calls[0].function.arguments.<key>: actual=string(len=4), expected=string(len=5)",
        ),
        (
            "type inside a tool schema",
            json!({"tools": [{"input_schema": {"type": "text"}}]}),
            json!({"tools": [{"input_schema": {"type": "image"}}]}),
            "tools[0].input_schema.<key>: actual=string(len=4), expected=string(len=5)",
        ),
        (
            "stop reason inside metadata",
            json!({"metadata": {"stop_reason": "end_turn"}}),
            json!({"metadata": {"stop_reason": "max_tokens"}}),
            "metadata.<key>: actual=string(len=8), expected=string(len=10)",
        ),
        (
            "stream flag inside metadata",
            json!({"metadata": {"stream": true}}),
            json!({"metadata": {"stream": false}}),
            "metadata.<key>: actual=bool, expected=bool",
        ),
        (
            "finish reason at the body root",
            json!({"finish_reason": "stop"}),
            json!({"finish_reason": "length"}),
            "<key>: actual=string(len=4), expected=string(len=6)",
        ),
    ];
    for (row, actual, expected, needle) in concealed {
        let summary = bounded_body_diff(&actual, &expected, &[]).expect("the pair diverges");
        for value in [
            "\"user\"",
            "\"assistant\"",
            "\"text\"",
            "\"image\"",
            "\"end_turn\"",
            "\"max_tokens\"",
            "\"stop\"",
            "\"length\"",
            "true",
            "false",
        ] {
            assert!(
                !summary.contains(value),
                "row `{row}`: {value} printed out of position: {summary}"
            );
        }
        assert!(
            summary.contains(needle),
            "row `{row}`: the location and shape must survive: {summary}"
        );
    }
}

/// An array inside free-form data keeps the walk in opaque scope, so
/// protocol-shaped structure beneath the index stays concealed. Each row
/// pairs the concealed shape with the same shape at a recognized location,
/// which does print.
#[test]
fn an_index_inside_opaque_data_keeps_protocol_shaped_structure_concealed() {
    let turns = |role: &str| json!([{"messages": [{"role": role}]}]);
    let rows: Vec<(&str, Value, Value, &str)> = vec![
        (
            "array under metadata",
            json!({"metadata": turns("user")}),
            json!({"metadata": turns("assistant")}),
            "value mismatch at metadata[0].<key>[0].<key>: actual=string(len=4), expected=string(len=9)",
        ),
        (
            "array as tool input",
            json!({"messages": [{"content": [{"type": "tool_use", "input": turns("user")}]}]}),
            json!({"messages": [{"content": [{"type": "tool_use", "input": turns("assistant")}]}]}),
            "value mismatch at messages[0].content[0].input[0].<key>[0].<key>: actual=string(len=4), expected=string(len=9)",
        ),
        (
            "array as Chat Completions tool-call arguments",
            json!({"messages": [{"tool_calls": [{"function": {"arguments": turns("user")}}]}]}),
            json!({"messages": [{"tool_calls": [{"function": {"arguments": turns("assistant")}}]}]}),
            "value mismatch at messages[0].tool_calls[0].function.arguments[0].<key>[0].<key>: actual=string(len=4), expected=string(len=9)",
        ),
        (
            "array under a custom key",
            json!({"KEYSENT-list": turns("user")}),
            json!({"KEYSENT-list": turns("assistant")}),
            "value mismatch at <key>[0].<key>[0].<key>: actual=string(len=4), expected=string(len=9)",
        ),
    ];
    let control = bounded_body_diff(
        &json!({"messages": [{"role": "user"}]}),
        &json!({"messages": [{"role": "assistant"}]}),
        &[],
    )
    .expect("the control pair diverges");
    assert!(
        control.contains(
            "value mismatch at messages[0].role: actual=string(len=4, \"user\"), \
             expected=string(len=9, \"assistant\")"
        ),
        "control: the same shape at a recognized location prints: {control}"
    );

    for (row, actual, expected, shown) in rows {
        let renderings = every_rendering(&actual, &expected);

        for rendering in &renderings {
            for needle in ["\"user\"", "\"assistant\"", "role", KEY_SENTINEL] {
                assert!(
                    !rendering.contains(needle),
                    "row `{row}`: `{needle}` leaked: {rendering:?}"
                );
            }
        }
        let summary = renderings.last().expect("the summary is rendered");
        assert!(
            summary.contains(shown),
            "row `{row}`: the location and shape must survive: {summary:?}"
        );
    }
}

/// A recognized key with an UNLISTED value prints the location and length
/// but not the value, while the listed value on the other side prints.
#[test]
fn an_unlisted_value_at_a_recognized_position_prints_by_length_only() {
    let actual = json!({"messages": [{"role": "VALSENT-role"}]});
    let expected = json!({"messages": [{"role": "user"}]});

    let summary = bounded_body_diff(&actual, &expected, &[]).expect("the pair diverges");

    assert!(!summary.contains(VALUE_SENTINEL), "{summary}");
    assert!(
        summary
            .contains("messages[0].role: actual=string(len=12), expected=string(len=4, \"user\")"),
        "{summary}"
    );
}

/// Two distinct custom keys render identically, but the comparison keeps
/// them as two divergences: the count and the enumerated entries both say
/// two, and neither name prints.
#[test]
fn distinct_custom_keys_stay_distinct_divergences_though_they_render_alike() {
    let actual = json!({"KEYSENT-one": "VALSENT-a", "KEYSENT-two": "VALSENT-b"});
    let expected = json!({"KEYSENT-one": "VALSENT-c", "KEYSENT-two": "VALSENT-d"});

    let divergences = diff_all(&actual, &expected, &[]);
    let summary = bounded_body_diff(&actual, &expected, &[]).expect("the pair diverges");

    assert_eq!(divergences.len(), 2);
    assert_ne!(divergences[0].path(), divergences[1].path());
    assert!(summary.starts_with("2 divergence(s): "), "{summary}");
    assert_eq!(
        summary.matches("value mismatch at <key>: ").count(),
        2,
        "{summary}"
    );
    for rendering in every_rendering(&actual, &expected) {
        assert!(!rendering.contains(KEY_SENTINEL), "{rendering}");
        assert!(!rendering.contains(VALUE_SENTINEL), "{rendering}");
    }
}

/// A committed driver leaf prints as is. Every name from the private root
/// prints as its walk position and length, however well formed, and so
/// does any driver-root name outside the leaf grammar.
#[test]
fn only_committed_driver_leaves_print_their_name() {
    use loader::NameForm::{DriverLeaf, RequestId};

    let leaf_at_cap = format!("{}__drv__cfg", "a".repeat(255 - 10));
    let leaf_over_cap = format!("{}__drv__cfg", "a".repeat(256 - 10));
    let printed = [
        ("driver leaf", "plain-turn-01__claude-code__anthropic-api"),
        (
            "driver leaf with a dotted variant",
            "plain-turn-01-fp__claude-code__anthropic-api.front-proxy",
        ),
        ("driver leaf at the byte cap", leaf_at_cap.as_str()),
    ];
    for (row, name) in printed {
        assert_eq!(
            loader::fixture_label(name, DriverLeaf, Some(4)),
            name,
            "{row}"
        );
    }

    let hex_id_at_cap = "0123456789abcdef".repeat(8);
    let concealed = [
        ("numeric id", RequestId, "20261218"),
        ("hex id", RequestId, "4f2a9c"),
        (
            "uuid-shaped id",
            RequestId,
            "0190c3a2-7b1e-7cc0-9e1f-0a3b5c7d9e11",
        ),
        ("hex id of 128 bytes", RequestId, hex_id_at_cap.as_str()),
        (
            "driver leaf in the private root",
            RequestId,
            "plain-turn-01__claude-code__anthropic-api",
        ),
        (
            "uuid-shaped id in the driver root",
            DriverLeaf,
            "0190c3a2-7b1e-7cc0-9e1f-0a3b5c7d9e11",
        ),
        (
            "uppercase leaf token",
            DriverLeaf,
            "NAMESENT__claude-code__anthropic-api",
        ),
        ("two leaf tokens", DriverLeaf, "plain-turn-01__claude-code"),
        ("four leaf tokens", DriverLeaf, "a__b__c__d"),
        ("empty leaf token", DriverLeaf, "a____c"),
        (
            "driver leaf over the byte cap",
            DriverLeaf,
            leaf_over_cap.as_str(),
        ),
        ("control characters", RequestId, "a\u{1b}]0;t\u{7}"),
        ("non-ascii", RequestId, "caf\u{e9}"),
        ("empty private name", RequestId, ""),
        ("empty leaf", DriverLeaf, ""),
    ];
    for (row, form, name) in concealed {
        let label = loader::fixture_label(name, form, Some(4));

        assert_eq!(label, format!("<fixture #4 len={}>", name.len()), "{row}");
    }
    assert_eq!(
        loader::fixture_label("4f2a9c", RequestId, None),
        "<fixture len=6>",
        "a fixture outside a walk has no position"
    );
}

/// The same leaf name prints as is when walked from a driver root and
/// as its position when walked from the private root.
#[test]
fn a_leaf_prints_from_the_driver_root_and_not_from_the_private_root() {
    let leaf = "plain-turn-01__claude-code__anthropic-api";
    let driver = tempfile::tempdir().unwrap();
    plant::plant_fixture(&driver.path().join("anthropic-api").join(leaf));
    let private = tempfile::tempdir().unwrap();
    plant::plant_fixture(&private.path().join(leaf));

    let from_driver = loader::discover_driver_fixtures(driver.path()).expect("the root walks");
    let from_private = load_private_corpus(private.path()).expect("the root opens");

    let driver_labels: Vec<String> = from_driver
        .fixtures
        .iter()
        .map(loader::Fixture::label)
        .collect();
    let private_labels: Vec<String> = from_private
        .fixtures
        .iter()
        .map(loader::Fixture::label)
        .collect();
    assert_eq!(driver_labels, [leaf]);
    assert_eq!(private_labels, [format!("<fixture #1 len={}>", leaf.len())]);
}

/// The k in `<fixture #k len=N>` is the directory's 1-based index in the
/// walk, which sorts bare names by their bytes, counts a symlinked
/// directory, and skips files and dangling links.
/// `xyz`, `xyz-1` and `xyz.q` order differently once a `/` is appended,
/// so a lookup that sorts `name/` strings would land on the wrong one.
#[test]
fn a_concealed_label_names_its_index_in_the_byte_ordered_walk() {
    let tmp = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    for name in ["xyz-2", "xyz", "xyz.q", "abc", "xyz-1", "XYZ"] {
        plant::plant_fixture(&tmp.path().join(name));
    }
    plant::plant_fixture(&elsewhere.path().join("target"));
    std::os::unix::fs::symlink(elsewhere.path().join("target"), tmp.path().join("xyz-link"))
        .unwrap();
    std::os::unix::fs::symlink(tmp.path().join("missing"), tmp.path().join("xyz-dangling"))
        .unwrap();
    std::fs::write(tmp.path().join("xyz-file"), b"").unwrap();

    let corpus = load_private_corpus(tmp.path()).expect("the root opens");

    let labels: Vec<String> = corpus.fixtures.iter().map(loader::Fixture::label).collect();
    assert_eq!(
        labels,
        [
            "<fixture #1 len=3>",
            "<fixture #2 len=3>",
            "<fixture #3 len=3>",
            "<fixture #4 len=5>",
            "<fixture #5 len=5>",
            "<fixture #6 len=8>",
            "<fixture #7 len=5>",
        ]
    );
    let names: Vec<&str> = corpus.fixtures.iter().map(|f| f.name.as_str()).collect();
    assert_eq!(
        names,
        ["XYZ", "abc", "xyz", "xyz-1", "xyz-2", "xyz-link", "xyz.q"],
        "the label's k is the name's 1-based index in this walk"
    );
}

/// One unloadable-entry row: its name, how it breaks a planted fixture,
/// and the class text the skip line must carry.
type UnloadableRow = (&'static str, fn(&Path), &'static str);

/// Every unloadable-entry class names the fixture file by its own name,
/// never the directory it sits in, and never a value from the file. Each
/// directory prints as its walk position, a well-formed request id as
/// much as a name carrying control characters.
#[test]
fn each_unloadable_class_names_only_the_file_and_the_directory_position() {
    let dir_name = "DIRSENT\u{1b}[2J";
    let rows: Vec<UnloadableRow> = vec![
        (
            "missing meta.json",
            |dir| std::fs::remove_file(dir.join(loader::META_JSON)).unwrap(),
            "missing required file: meta.json",
        ),
        (
            "meta.json type error",
            |dir| {
                let mut meta = plant::current_meta();
                meta["stream"] = json!(SENTINEL);
                plant::write_required_files(dir, &meta);
            },
            "json parse error in meta.json: json Data error at line",
        ),
        (
            "unsupported schema major",
            |dir| {
                let mut meta = plant::current_meta();
                meta["schema_version"] = json!(99);
                plant::write_required_files(dir, &meta);
            },
            "unsupported fixture schema_version 99 in meta.json: this loader reads major 1",
        ),
        (
            "header file of the wrong shape",
            |dir| {
                std::fs::write(
                    dir.join(loader::INGRESS_HEADERS),
                    format!("[\"{SENTINEL}\"]"),
                )
                .unwrap();
            },
            "invalid header file format in ingress_request.headers.json",
        ),
        (
            "truncated body",
            |dir| {
                std::fs::write(
                    dir.join(loader::INGRESS_BODY),
                    format!("{{\"a\": \"{SENTINEL}... [truncated at 64 bytes]"),
                )
                .unwrap();
            },
            "ingress_request.json ends with routectl's own trace truncation marker \
             `... [truncated at 64 bytes]`",
        ),
    ];

    for (row, break_it, want) in rows {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join(dir_name);
        plant::plant_fixture(&dir);
        break_it(&dir);
        let request_id = tmp.path().join("0190c3a2-7b1e-7cc0-9e1f-0a3b5c7d9e11");
        plant::plant_fixture(&request_id);
        break_it(&request_id);
        let raw = loader::load_fixture(&dir).expect_err(row).to_string();
        assert!(
            raw.contains("DIRSENT"),
            "{row}: control: Display names the path"
        );

        let corpus = load_private_corpus(tmp.path()).expect("the root opens");

        assert_eq!(corpus.skip_lines.len(), 2, "{row}");
        let id_line = &corpus.skip_lines[0];
        assert!(
            id_line.starts_with("[replay] skipping unloadable fixture `<fixture #1 len=36>`: "),
            "{row}: {id_line}"
        );
        assert!(id_line.contains(want), "{row}: {id_line}");
        assert!(!id_line.contains("0190c3a2"), "{row}: {id_line}");
        let line = &corpus.skip_lines[1];
        assert!(
            line.starts_with("[replay] skipping unloadable fixture `<fixture #2 len=11>`: "),
            "{row}: {line}"
        );
        assert!(line.contains(want), "{row}: {line}");
        assert!(!line.contains("DIRSENT"), "{row}: {line}");
        assert!(!line.contains(SENTINEL), "{row}: {line}");
        assert!(!line.chars().any(char::is_control), "{row}: {line:?}");
    }
}

/// A malformed captured header pair is logged naming the header only when
/// it is standard, and never its value.
#[test]
fn a_malformed_header_note_names_only_a_standard_header() {
    use crate::common::replay::harness::{MalformedHeader, malformed_header_note};

    let custom = malformed_header_note("x-HDRSENT\u{1b}", MalformedHeader::Name);
    let standard = malformed_header_note("Content-Type", MalformedHeader::Value);

    assert_eq!(
        custom,
        "[replay] dropping malformed header name <header>(len=10) (header value not echoed; \
         fix the fixture's *.headers.json)"
    );
    assert_eq!(
        standard,
        "[replay] dropping malformed header value on content-type (value not echoed; fix the \
         fixture's *.headers.json)"
    );
}

/// An upstream status prints by number only when it is on the fixed list;
/// any other prints as its class.
#[test]
fn an_upstream_error_class_prints_only_a_listed_status() {
    let rows = [
        (429, "upstream(status=429)"),
        (0, "upstream(status=0)"),
        (418, "upstream(status=4xx)"),
        (599, "upstream(status=5xx)"),
    ];

    for (status, want) in rows {
        let class = error_class(&Error::upstream(SENTINEL, status, SENTINEL));

        assert_eq!(class, want, "status {status}");
    }
}
