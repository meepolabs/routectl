use std::ffi::OsStr;
use std::io::Read;
use std::path::Path;
use std::time::{Duration, Instant};

use super::{
    CONFIG_SUBDIR, Drained, MARKER_FILE, check_child_env, drain, join_reader, run_failure,
};
#[cfg(unix)]
use super::{DRAIN_GRACE, spawn, spawn_and_wait};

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

/// A pipe that yields `prefix` and then fails, like a read error mid-stream.
struct BrokenPipe {
    prefix: &'static [u8],
}

impl Read for BrokenPipe {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.prefix.is_empty() {
            return Err(std::io::Error::other("synthetic read failure"));
        }
        let len = self.prefix.len().min(buf.len());
        buf[..len].copy_from_slice(&self.prefix[..len]);
        self.prefix = &self.prefix[len..];
        Ok(len)
    }
}

#[test]
fn a_pipe_read_error_fails_the_run_and_names_the_pipe() {
    let rows: [(&str, &'static [u8]); 2] = [
        ("fails before any output", b""),
        (
            "fails after a passing summary",
            b"routectl-test-child-passed\ntest result: ok. 1 passed;\n",
        ),
    ];
    for (row, prefix) in rows {
        // Arrange
        let reader = drain(BrokenPipe { prefix }, "stdout").expect("start the reader");
        let stderr = Drained::Read(String::new());

        // Act
        let stdout = join_reader(Some(reader), Instant::now() + Duration::from_secs(5));
        let failure = run_failure(
            "some::row",
            None,
            &[("stdout", &stdout), ("stderr", &stderr)],
        );

        // Assert
        let failure = failure.unwrap_or_else(|| panic!("{row}: a read error passed the run"));
        assert!(
            failure.contains("child's stdout failed: synthetic read failure"),
            "{row}: {failure}"
        );
    }
}

/// Marks this module's fixture processes, so a leftover one can be found by
/// its command line.
#[cfg(unix)]
const FIXTURE_MARKER: &str = "routectl-testkit-drain-fixture";

/// How long a fixture descendant holds the child's pipes before it ends by
/// itself: past [`DRAIN_GRACE`] and past each row's bound.
#[cfg(unix)]
const DESCENDANT_SECS: u64 = 4;

/// A shell child that starts a descendant holding both its pipes, creates
/// `<dir>/ready` once that descendant exists, then runs `tail`. The
/// descendant creates `<dir>/ready.ended` as its last act.
#[cfg(unix)]
fn lingering_child(tail: &str, dir: &Path) -> std::process::Command {
    use std::process::{Command, Stdio};
    let script = format!(
        "sh -c 'sleep {DESCENDANT_SECS}; : > \"$1\"' {FIXTURE_MARKER} \"$1.ended\" & \
         : > \"$1\"; {tail}"
    );
    let mut command = Command::new("sh");
    command
        .args(["-c", &script, "sh"])
        .arg(dir.join("ready"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

/// Wait until `path` exists, failing past `bound`.
#[cfg(unix)]
fn wait_for_file(path: &Path, bound: Duration) {
    let waiting = Instant::now();
    while !path.exists() {
        assert!(
            waiting.elapsed() < bound,
            "{} never appeared",
            path.display()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// How a lingering-pipe row ends its child.
#[cfg(unix)]
#[derive(Clone, Copy)]
enum Ending {
    /// The child exits by itself; its descendant keeps the pipes open.
    Exits,
    /// The child overruns this deadline and is killed.
    Overruns(Duration),
    /// The run is dropped while the child still runs, as on a panic.
    Dropped,
}

/// What a row's run left behind: the failure or drop note (`None` when the
/// run passed silently) and how long the ending step took.
#[cfg(unix)]
type Outcome = (Option<String>, Duration);

#[cfg(unix)]
fn end_run(ending: Ending, dir: &Path, path: &'static str) -> Outcome {
    match ending {
        Ending::Exits => wait_out(lingering_child("exit 0", dir), path, Duration::from_mins(1)),
        Ending::Overruns(deadline) => {
            wait_out(lingering_child("exec sleep 60", dir), path, deadline)
        }
        Ending::Dropped => {
            let mut spawned = spawn(lingering_child("exec sleep 60", dir), path);
            let (sender, notes) = std::sync::mpsc::channel();
            spawned.report = Box::new(move |note| {
                let _ = sender.send(note.to_owned());
            });
            wait_for_file(&dir.join("ready"), Duration::from_secs(10));
            let dropping = Instant::now();
            drop(spawned);
            (notes.try_recv().ok(), dropping.elapsed())
        }
    }
}

#[cfg(unix)]
fn wait_out(command: std::process::Command, path: &str, deadline: Duration) -> Outcome {
    let started = Instant::now();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        drop(spawn_and_wait(command, path, deadline));
    }));
    (
        result.err().map(|panic| panic_text(&*panic)),
        started.elapsed(),
    )
}

#[cfg(unix)]
#[test]
fn a_descendant_holding_the_child_pipes_fails_the_run_within_a_bound() {
    use std::sync::mpsc;

    // Arrange: each row's child leaves a descendant holding both pipes for
    // longer than the row may take, so only a bounded drain meets the bound.
    // The bound covers the whole run for the exit and deadline rows, and the
    // drop alone for the drop row.
    const RUN_BOUND: Duration = Duration::from_secs(3);
    const DROP_BOUND: Duration = Duration::from_millis(500);
    assert!(DRAIN_GRACE + Duration::from_millis(500) * 2 < RUN_BOUND);
    assert!(RUN_BOUND < Duration::from_secs(DESCENDANT_SECS));
    let rows: [(&str, Ending, Duration, &[&str]); 3] = [
        (
            "child exits",
            Ending::Exits,
            RUN_BOUND,
            &["the child exits child still holds its stdout and stderr open"],
        ),
        (
            "child overruns its deadline",
            Ending::Overruns(Duration::from_millis(500)),
            RUN_BOUND,
            &["did not finish within 500ms and was killed", "still holds"],
        ),
        (
            "run dropped",
            Ending::Dropped,
            DROP_BOUND,
            &["the run dropped child was dropped before its stdout and stderr"],
        ),
    ];
    let dir = tempfile::tempdir().expect("tempdir");
    let mut pending = Vec::new();
    for (row, ending, _, _) in rows {
        let row_dir = dir.path().join(row.replace(' ', "-"));
        std::fs::create_dir(&row_dir).expect("row dir");
        let (sender, outcome) = mpsc::channel();
        let thread_dir = row_dir.clone();
        std::thread::spawn(move || {
            // Act
            let _ = sender.send(end_run(ending, &thread_dir, row));
        });
        pending.push((row_dir, outcome));
    }

    // Assert
    for ((row_dir, outcome), (row, _, bound, names)) in pending.into_iter().zip(rows) {
        let (text, took) = outcome
            .recv_timeout(RUN_BOUND + Duration::from_secs(10))
            .unwrap_or_else(|_| panic!("{row}: never returned"));
        assert!(took < bound, "{row}: took {took:?}, past {bound:?}");
        let text = text.unwrap_or_else(|| panic!("{row}: ended without naming the held pipes"));
        for name in names {
            assert!(text.contains(name), "{row}: does not name {name:?}: {text}");
        }
        let lifetime = Duration::from_secs(DESCENDANT_SECS + 10);
        wait_for_file(&row_dir.join("ready.ended"), lifetime);
    }
}

#[cfg(unix)]
fn panic_text(panic: &(dyn std::any::Any + Send)) -> String {
    panic
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| panic.downcast_ref::<&str>().map(|text| (*text).to_owned()))
        .unwrap_or_default()
}
