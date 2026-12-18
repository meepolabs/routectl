use std::ffi::OsStr;
use std::path::Path;

use super::{CONFIG_SUBDIR, MARKER_FILE, check_child_env};
#[cfg(unix)]
use super::{spawn, spawn_and_wait};

/// Row name, marker value, scratch variable, config home variable, accepted.
type EnvRow<'a> = (&'a str, &'a str, Option<&'a OsStr>, Option<&'a OsStr>, bool);

#[test]
fn check_child_env_accepts_only_a_scratch_root_this_helper_laid_out() {
    // Arrange: a temp root holding one laid-out scratch root and one without
    // a marker file, and a full layout beside the temp root, outside it.
    const NAMED: &str = "some::module::a_test";
    let base = tempfile::tempdir().expect("base");
    let temp = base.path().join("temp");
    let lay_out = |root: &Path, marker: bool| {
        std::fs::create_dir_all(root.join(CONFIG_SUBDIR)).expect("config home");
        if marker {
            std::fs::write(root.join(MARKER_FILE), NAMED).expect("marker file");
        }
        (root.as_os_str().to_owned(), root.join(CONFIG_SUBDIR))
    };
    let (root, home) = lay_out(&temp.join("scratch"), true);
    let (unmarked, unmarked_home) = lay_out(&temp.join("unmarked"), false);
    let (outside, outside_home) = lay_out(&base.path().join("outside"), true);
    let (root, unmarked, outside) = (root.as_os_str(), unmarked.as_os_str(), outside.as_os_str());
    let (home, unmarked_home, outside_home) = (
        home.as_os_str(),
        unmarked_home.as_os_str(),
        outside_home.as_os_str(),
    );
    let rows: [EnvRow; 7] = [
        ("laid out", NAMED, Some(root), Some(home), true),
        ("scratch unset", NAMED, None, Some(home), false),
        ("config home unset", NAMED, Some(root), None, false),
        (
            "config home elsewhere",
            NAMED,
            Some(root),
            Some(outside_home),
            false,
        ),
        (
            "outside the temp dir",
            NAMED,
            Some(outside),
            Some(outside_home),
            false,
        ),
        (
            "no marker file",
            NAMED,
            Some(unmarked),
            Some(unmarked_home),
            false,
        ),
        (
            "marker names another test",
            "some::module::other",
            Some(root),
            Some(home),
            false,
        ),
    ];

    for (row, named, scratch_env, config_env, accepted) in rows {
        // Act
        let checked = check_child_env(OsStr::new(named), scratch_env, config_env, &temp);

        // Assert
        assert_eq!(checked.is_ok(), accepted, "{row}: {checked:?}");
        if accepted {
            assert_eq!(checked.unwrap().as_os_str(), home, "{row}");
        }
    }
}

/// How a lingering-pipe row ends its child.
#[cfg(unix)]
#[derive(Clone, Copy)]
enum Ending {
    /// The child exits by itself; its descendant keeps the pipes open.
    Exits,
    /// The child overruns its deadline and is killed.
    Overruns,
    /// The run is dropped while the child still runs, as on a panic.
    Dropped,
}

/// Row name, how the child ends, the shell tail after it starts its
/// descendant, and the fragments the failure must name (`None`: the run is
/// dropped and only has to return).
#[cfg(unix)]
type PipeRow = (
    &'static str,
    Ending,
    &'static str,
    Option<&'static [&'static str]>,
);

#[cfg(unix)]
#[test]
fn a_descendant_holding_the_child_pipes_fails_the_run_within_a_bound() {
    use std::process::{Command, Stdio};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    // Arrange: each child starts a descendant that inherits both pipes and
    // outlives the test's own bound, then records both pids.
    const DESCENDANT_SECS: &str = "30";
    const TEST_BOUND: Duration = Duration::from_secs(15);
    let rows: [PipeRow; 3] = [
        (
            "child exits",
            Ending::Exits,
            "exit 0",
            Some(&["still holds", "stdout"]),
        ),
        (
            "child overruns its deadline",
            Ending::Overruns,
            "exec sleep 60",
            Some(&["was killed", "still holds"]),
        ),
        ("run dropped", Ending::Dropped, "exec sleep 60", None),
    ];
    let dir = tempfile::tempdir().expect("tempdir");
    let started = Instant::now();
    let mut pending = Vec::new();
    for (row, ending, tail, _) in rows {
        let pid_file = dir.path().join(row.replace(' ', "-"));
        let mut command = Command::new("sh");
        command
            .args([
                "-c",
                &format!("sleep {DESCENDANT_SECS} & echo $$ $! > \"$1\"; {tail}"),
            ])
            .args(["sh", pid_file.to_str().expect("a UTF-8 temp path")])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let (sender, outcome) = mpsc::channel();
        let watched = pid_file.clone();
        std::thread::spawn(move || {
            // Act
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match ending {
                Ending::Exits => drop(spawn_and_wait(command, row, Duration::from_mins(1))),
                Ending::Overruns => drop(spawn_and_wait(command, row, Duration::from_secs(2))),
                Ending::Dropped => {
                    let spawned = spawn(command, row);
                    wait_for(|| watched.exists(), "the pid file");
                    drop(spawned);
                }
            }));
            let _ = sender.send(result.map_err(|panic| panic_text(&*panic)));
        });
        pending.push((row, pid_file, outcome));
    }

    // Assert
    let mut failures = Vec::new();
    let mut pids = Vec::new();
    for ((row, pid_file, outcome), (_, _, _, names)) in pending.into_iter().zip(rows) {
        let waited = outcome.recv_timeout(TEST_BOUND.saturating_sub(started.elapsed()));
        if let Ok(recorded) = std::fs::read_to_string(&pid_file) {
            pids.extend(
                recorded
                    .split_whitespace()
                    .map(|pid| pid.parse::<i32>().expect("a pid")),
            );
        }
        match (waited, names) {
            (Err(_), _) => failures.push(format!("{row}: still running after {TEST_BOUND:?}")),
            (Ok(Ok(())), Some(_)) => failures.push(format!("{row}: passed with truncated output")),
            (Ok(Err(text)), Some(names)) if !names.iter().all(|name| text.contains(name)) => {
                failures.push(format!("{row}: failure does not name {names:?}: {text}"));
            }
            (Ok(Err(text)), None) => failures.push(format!("{row}: drop panicked: {text}")),
            _ => {}
        }
    }
    for pid in &pids {
        let _ = nix::sys::signal::kill(nix::unistd::Pid::from_raw(*pid), nix::sys::signal::SIGKILL);
    }
    wait_for(
        || pids.iter().all(|pid| !alive(*pid)),
        "every child and descendant to be gone",
    );
    assert_eq!(pids.len(), 6, "each row records its child and descendant");
    assert!(failures.is_empty(), "{failures:#?}");
    #[cfg(target_os = "linux")]
    wait_for(|| reader_threads() == 0, "every pipe reader to end");
}

#[cfg(unix)]
fn wait_for(done: impl Fn() -> bool, what: &str) {
    let started = std::time::Instant::now();
    while !done() {
        assert!(
            started.elapsed() < std::time::Duration::from_secs(10),
            "timed out waiting for {what}"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

#[cfg(unix)]
fn alive(pid: i32) -> bool {
    nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_ok()
}

/// Live threads of this process named like the pipe readers.
#[cfg(target_os = "linux")]
fn reader_threads() -> usize {
    std::fs::read_dir("/proc/self/task")
        .expect("list this process's threads")
        .filter_map(|task| std::fs::read_to_string(task.ok()?.path().join("comm")).ok())
        .filter(|name| name.starts_with("test-child-"))
        .count()
}

#[cfg(unix)]
fn panic_text(panic: &(dyn std::any::Any + Send)) -> String {
    panic
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| panic.downcast_ref::<&str>().map(|text| (*text).to_owned()))
        .unwrap_or_default()
}
