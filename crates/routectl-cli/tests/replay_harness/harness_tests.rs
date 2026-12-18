use std::path::PathBuf;

use crate::common::replay::{
    harness::{
        FixtureOutcome, ReplayTally, driver_root, enrichment_skip_reason, load_local_corpus,
        local_root,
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

#[test]
fn absent_local_corpus_is_a_named_skip() {
    let tmp = tempfile::tempdir().unwrap();

    let loaded = load_local_corpus("some_replay_all", &tmp.path().join("captured"));

    assert!(loaded.is_none());
}

#[test]
#[should_panic(expected = "is present but loaded 0 fixtures")]
fn present_but_empty_local_corpus_fails() {
    let tmp = tempfile::tempdir().unwrap();

    load_local_corpus("some_replay_all", tmp.path());
}

#[test]
#[should_panic(expected = "is present but loaded 0 fixtures")]
fn present_corpus_of_only_unloadable_entries_fails() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("broken");
    plant::plant_fixture(&dir);
    std::fs::remove_file(dir.join(loader::META_JSON)).unwrap();

    load_local_corpus("some_replay_all", tmp.path());
}

/// Plants a corpus whose every fixture is on an enrichment-dependent
/// model, so each one skips through the real skip predicate.
fn tally_all_skipping_corpus() -> (usize, ReplayTally) {
    let tmp = tempfile::tempdir().unwrap();
    for name in ["a", "b"] {
        let dir = tmp.path().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        let mut meta = plant::current_meta();
        meta["model"] = serde_json::json!("deepseek-chat");
        plant::write_required_files(&dir, &meta);
    }
    let fixtures = load_local_corpus("some_replay_all", tmp.path()).unwrap();
    let mut tally = ReplayTally::default();
    for fixture in &fixtures {
        let reason = enrichment_skip_reason(fixture).expect("planted model skips");
        tally.record("test", &fixture.name, Ok(FixtureOutcome::Skipped(reason)));
    }
    (fixtures.len(), tally)
}

#[test]
#[should_panic(expected = "2 fixture(s) loaded but 0 asserted (2 skipped)")]
fn loaded_corpus_with_every_fixture_skipped_fails() {
    let (loaded, tally) = tally_all_skipping_corpus();

    tally.assert_verdict("some_replay_all", "test", loaded);
}

#[test]
fn one_asserted_fixture_passes_the_verdict() {
    let (loaded, mut tally) = tally_all_skipping_corpus();
    tally.record("test", "c", Ok(FixtureOutcome::Asserted));

    tally.assert_verdict("some_replay_all", "test", loaded + 1);
}

#[test]
#[should_panic(expected = "1 test failure(s)")]
fn a_failed_fixture_fails_the_verdict() {
    let mut tally = ReplayTally::default();
    tally.record("test", "a", Ok(FixtureOutcome::Asserted));
    tally.record("test", "b", Err("mismatch".into()));

    tally.assert_verdict("some_replay_all", "test", 2);
}
