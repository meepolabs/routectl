use std::path::PathBuf;
use std::time::Duration;

use super::CookieFileProbe;

const SHORT: Duration = Duration::from_millis(300);
const BOUND: Duration = Duration::from_secs(5);

fn scratch_path() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("scratch");
    let path = dir.path().join("cookies").join("chatgpt.json");
    std::fs::create_dir(path.parent().expect("parent")).expect("cookies folder");
    (dir, path)
}

#[test]
fn a_blocking_read_is_seen_and_does_not_count_as_a_replacement() {
    // Arrange
    let (_dir, path) = scratch_path();
    let probe = CookieFileProbe::arm(&path);

    // Act
    let bytes = std::fs::read(&path).expect("read the probe");

    // Assert
    assert!(bytes.is_empty());
    assert!(probe.was_read_within(BOUND));
    assert!(!probe.was_replaced_within(SHORT));
}

#[test]
fn an_atomic_rename_over_the_path_is_seen_and_does_not_count_as_a_read() {
    // Arrange
    let (_dir, path) = scratch_path();
    let probe = CookieFileProbe::arm(&path);
    let staged = path.with_file_name("staged.json");
    std::fs::write(&staged, b"[]\n").expect("stage");

    // Act
    std::fs::rename(&staged, &path).expect("rename over the probe");

    // Assert
    assert!(probe.was_replaced_within(BOUND));
    assert!(!probe.was_read_within(SHORT));
}

#[test]
fn an_untouched_probe_reports_neither_and_its_drop_returns() {
    // Arrange
    let (_dir, path) = scratch_path();
    let probe = CookieFileProbe::arm(&path);

    // Act
    let read = probe.was_read_within(SHORT);
    let replaced = probe.was_replaced_within(SHORT);
    drop(probe);

    // Assert
    assert!(!read);
    assert!(!replaced);
}

#[test]
#[should_panic(expected = "is not inside a scratch folder")]
fn arming_outside_a_scratch_folder_under_the_temp_dir_panics() {
    let outside = std::env::current_dir()
        .expect("cwd")
        .join("cookie-probe-must-not-exist.json");
    let _probe = CookieFileProbe::arm(&outside);
}
