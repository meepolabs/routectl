use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use super::{CookieFileProbe, OVERRIDE_ENV};
use crate::child_process::{in_child, is_child};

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

/// Set only on the middle process a nested test spawns itself.
const LEVEL_ENV: &str = "ROUTECTL_NESTED_CHILD_LEVEL";
const MIDDLE: &str = "middle";
/// The override value the middle process held, under a name the launcher
/// does not treat specially.
const MIDDLE_OVERRIDE_ENV: &str = "ROUTECTL_NESTED_TEST_MIDDLE_OVERRIDE";
/// How long the test waits for its middle process before killing it.
const MIDDLE_DEADLINE: Duration = Duration::from_mins(5);

struct MiddleRun {
    status: ExitStatus,
    stdout: String,
    stderr: String,
}

/// Written by the inner child next to the override path once `check`
/// returned, so the test sees the inner body ran without trusting the middle.
const INNER_PASSED_FILE: &str = "inner-passed";

/// Printed by a middle process once its inner child passed.
fn middle_passed(test: &str) -> String {
    format!("routectl-nested-middle-passed:{test}")
}

/// Run `test` again in a middle process with a cleared environment holding
/// only `PATH`, `TMPDIR`, the level marker and `extra_env`, killing it once
/// [`MIDDLE_DEADLINE`] passes. The middle is spawned without the child
/// launcher's markers, so its own [`in_child`] call spawns a fresh child
/// instead of running the body there.
fn run_middle(test: &str, extra_env: &[(&str, &OsStr)]) -> MiddleRun {
    let logs = tempfile::tempdir().expect("middle log scratch");
    let (out, err) = (logs.path().join("stdout"), logs.path().join("stderr"));
    let (_crate, module) = module_path!()
        .split_once("::")
        .expect("a crate-qualified module");
    let path = format!("{module}::{test}");
    let mut command = Command::new(std::env::current_exe().expect("the running test binary"));
    command
        .args([path.as_str(), "--exact", "--nocapture", "--test-threads=1"])
        .env_clear()
        .stdin(Stdio::null())
        .stdout(File::create(&out).expect("middle stdout file"))
        .stderr(File::create(&err).expect("middle stderr file"));
    for key in ["PATH", "TMPDIR"] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    command.env(LEVEL_ENV, MIDDLE);
    for (key, value) in extra_env {
        command.env(key, value);
    }
    let mut child = command.spawn().expect("spawn the middle process");
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().expect("poll the middle process") {
            break Some(status);
        }
        if started.elapsed() >= MIDDLE_DEADLINE {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let read = |file: &Path| {
        String::from_utf8_lossy(&std::fs::read(file).unwrap_or_default()).into_owned()
    };
    let (stdout, stderr) = (read(&out), read(&err));
    let status = status.unwrap_or_else(|| {
        panic!("the {path} middle process was killed at its deadline\n{stdout}\n{stderr}")
    });
    MiddleRun {
        status,
        stdout,
        stderr,
    }
}

/// Run `test` in a middle process whose own environment carries
/// `ROUTECTL_COOKIE_FILE` at a scratch path, have the middle run `test` in an
/// inner child through [`in_child`], forwarding the override only when
/// `forward` is set, and hand the override as the inner child sees it, plus
/// the value the middle held, to `check`.
fn nested_override_run(test: &str, forward: bool, check: fn(Option<OsString>, OsString)) {
    if is_child() {
        in_child(module_path!(), test, &[], |home| {
            let temp_root = std::env::temp_dir().canonicalize().expect("temp dir");
            assert!(
                home.canonicalize()
                    .expect("inner home")
                    .starts_with(temp_root),
                "the inner child must run on its own scratch config home"
            );
            let held = std::env::var_os(MIDDLE_OVERRIDE_ENV).expect("the middle's override");
            let passed = Path::new(&held).with_file_name(INNER_PASSED_FILE);
            check(std::env::var_os(OVERRIDE_ENV), held);
            std::fs::write(passed, test).expect("record the inner pass");
        });
    } else if std::env::var(LEVEL_ENV).as_deref() == Ok(MIDDLE) {
        assert_eq!(
            std::env::var_os("XDG_CONFIG_HOME"),
            None,
            "the middle process must carry no config home of its own"
        );
        spawn_inner(test, forward);
        println!("\n{}", middle_passed(test));
    } else {
        let scratch = tempfile::tempdir().expect("override scratch");
        let planned = scratch.path().join("chatgpt.json");
        let run = run_middle(test, &[(OVERRIDE_ENV, planned.as_os_str())]);
        assert!(
            run.status.success()
                && run.stdout.lines().any(|line| line == middle_passed(test))
                && run.stdout.contains("test result: ok. 1 passed;"),
            "the middle process must pass and print its marker; status {}\n\
             --- middle stdout ---\n{}\n--- middle stderr ---\n{}",
            run.status,
            run.stdout,
            run.stderr
        );
        let inner = std::fs::read_to_string(planned.with_file_name(INNER_PASSED_FILE));
        assert_eq!(
            inner.ok().as_deref(),
            Some(test),
            "the inner child must have run its check"
        );
    }
}

/// In the middle process: run the inner child.
fn spawn_inner(test: &str, forward: bool) {
    let seen = std::env::var(OVERRIDE_ENV).expect("the middle carries the override");
    let mut inner_env = vec![(MIDDLE_OVERRIDE_ENV, seen.clone())];
    if forward {
        inner_env.push((OVERRIDE_ENV, seen));
    }
    in_child(module_path!(), test, &inner_env, |_| {
        panic!("the middle process must spawn the inner child, not run its body")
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
