use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::{CookieFileProbe, OVERRIDE_ENV};
use crate::ScopedEnv;
use crate::child_process::in_child;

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

/// Which run of a nested test this process is: the child the test spawns
/// (`outer`), or the child that child spawns in turn (`inner`).
const LEVEL_ENV: &str = "ROUTECTL_NESTED_TEST_LEVEL";
/// The outer child's config home, so the inner child can tell it got its own.
const OUTER_HOME_ENV: &str = "ROUTECTL_NESTED_TEST_OUTER_HOME";
/// The override value the outer child held, under a name the launcher does
/// not treat specially.
const OUTER_OVERRIDE_ENV: &str = "ROUTECTL_NESTED_TEST_OUTER_OVERRIDE";

/// The child launcher's private marker variables, copied because they are
/// not public. If they are renamed, the nested call runs no inner child and
/// the inner-level assertions never pass.
const CHILD_MARKERS: [&str; 2] = ["ROUTECTL_TEST_CHILD", "ROUTECTL_TEST_CHILD_SCRATCH"];

/// Run `test` in a child whose own environment carries `ROUTECTL_COOKIE_FILE`
/// at a scratch path, have that child run `test` again in a child of its own
/// through [`in_child`], forwarding the override only when `forward` is set,
/// and hand the override as the inner child sees it, plus the value the outer
/// child held, to `check`.
fn nested_override_run(test: &str, forward: bool, check: fn(Option<OsString>, OsString)) {
    let scratch = tempfile::tempdir().expect("override scratch");
    let planned = scratch.path().join("chatgpt.json").display().to_string();
    let outer_env = [(OVERRIDE_ENV, planned), (LEVEL_ENV, "outer".to_owned())];
    in_child(
        module_path!(),
        test,
        &outer_env,
        |home| match std::env::var(LEVEL_ENV).as_deref() {
            Ok("outer") => spawn_inner(test, forward, home),
            Ok("inner") => {
                let outer_home = std::env::var_os(OUTER_HOME_ENV).expect("the outer home");
                assert_ne!(
                    home.as_os_str(),
                    outer_home,
                    "the inner child must run on its own scratch config home"
                );
                let held = std::env::var_os(OUTER_OVERRIDE_ENV).expect("the outer override");
                check(std::env::var_os(OVERRIDE_ENV), held);
            }
            other => panic!("unexpected nesting level {other:?}"),
        },
    );
}

/// In the outer child: clear the launcher's markers so [`in_child`] spawns
/// instead of taking the child branch, then run the inner child.
fn spawn_inner(test: &str, forward: bool, home: &Path) {
    let seen = std::env::var(OVERRIDE_ENV).expect("the outer child carries the override");
    let _cleared = CHILD_MARKERS.map(ScopedEnv::unset);
    let mut inner_env = vec![
        (LEVEL_ENV, "inner".to_owned()),
        (OUTER_HOME_ENV, home.display().to_string()),
        (OUTER_OVERRIDE_ENV, seen.clone()),
    ];
    if forward {
        inner_env.push((OVERRIDE_ENV, seen));
    }
    in_child(module_path!(), test, &inner_env, |_| {
        panic!("the outer child must spawn the inner child, not run its body")
    });
}

#[test]
fn a_child_does_not_pass_its_cookie_override_on_to_its_own_child() {
    nested_override_run(
        "a_child_does_not_pass_its_cookie_override_on_to_its_own_child",
        false,
        |seen, _| assert_eq!(seen, None, "the inner child must not see the override"),
    );
}

#[test]
fn a_cookie_override_passed_explicitly_reaches_the_nested_child() {
    nested_override_run(
        "a_cookie_override_passed_explicitly_reaches_the_nested_child",
        true,
        |seen, held| {
            assert_eq!(
                seen,
                Some(held),
                "control: an explicitly passed override reaches the inner child"
            );
        },
    );
}
