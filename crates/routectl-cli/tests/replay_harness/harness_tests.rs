use std::path::{Path, PathBuf};

use routectl_core::{Error, RefusalReason};

use crate::common::replay::{
    harness::{
        CorpusCounts, DiagnosticOutcome, FixtureOutcome, ReplayTally, driver_root,
        enrichment_skip_reason, error_class, json_error_class, load_private_corpus, local_root,
    },
    loader, plant,
};

const SENTINEL: &str = "sentinel-captured-value-9d2b";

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
        tally.record("test", &fixture.name, Ok(FixtureOutcome::Skipped(reason)));
    }
    tally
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
    let dir = tmp.path().join("mistyped-meta");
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
        line.contains("`mistyped-meta`") && line.contains("json parse error in meta.json"),
        "the line names the directory, the file and the class: {line}"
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

    tally.record("test", "c", Ok(FixtureOutcome::Asserted));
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

    tally.record("test", "b", Err("mismatch at model".into()));
    let outcome = tally.outcome();

    let DiagnosticOutcome::Difference { counts, failures } = outcome else {
        panic!("expected DIFFERENCE");
    };
    assert_eq!((counts.asserted, counts.failed), (0, 1));
    assert_eq!(failures, vec!["fixture `b`: mismatch at model".to_string()]);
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
