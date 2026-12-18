use std::path::{Path, PathBuf};

use crate::common::replay::{
    harness::{
        CorpusCounts, DiagnosticOutcome, FixtureOutcome, ReplayTally, driver_root,
        enrichment_skip_reason, load_private_corpus, local_root,
    },
    loader, plant,
};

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
