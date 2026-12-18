use std::ffi::OsStr;
use std::path::Path;

use super::{CONFIG_SUBDIR, MARKER_FILE, check_child_env};
#[cfg(unix)]
use super::{DRAIN_GRACE, Pipe, Spawned, finish, spawn_piped};
#[cfg(unix)]
use std::io::Read;
#[cfg(unix)]
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
#[cfg(unix)]
use std::time::{Duration, Instant};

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

/// Marks this module's fixture processes, so a leftover one can be found by
/// its command line.
#[cfg(unix)]
const FIXTURE_MARKER: &str = "routectl-testkit-drain-fixture";

/// How long a fixture descendant holds the child's pipes after it signals
/// readiness, before it ends by itself: past [`DRAIN_GRACE`] and past each
/// row's bound.
#[cfg(unix)]
const DESCENDANT_SECS: u64 = 6;

/// How long a row waits for its fixture descendant to signal readiness.
/// Separate from any runner deadline, which starts only once it has.
#[cfg(unix)]
const READY_BOUND: Duration = Duration::from_secs(10);

/// A `sh -c script` command over only `PATH`, with both output pipes piped.
#[cfg(unix)]
fn fixture_shell(script: &str) -> std::process::Command {
    use std::process::{Command, Stdio};
    let mut command = Command::new("sh");
    command
        .args(["-c", script, FIXTURE_MARKER])
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(path) = std::env::var_os("PATH") {
        command.env("PATH", path);
    }
    command
}

/// A shell child that starts a descendant holding both its pipes, then runs
/// `tail`. The descendant creates `<dir>/ready` and then holds the pipes for
/// [`DESCENDANT_SECS`] before it ends.
#[cfg(unix)]
fn lingering_child(tail: &str, dir: &Path) -> std::process::Command {
    let script =
        format!("sh -c ': > \"$1\"; sleep {DESCENDANT_SECS}; :' {FIXTURE_MARKER} \"$1\" & {tail}");
    let mut command = fixture_shell(&script);
    command.arg(dir.join("ready"));
    command
}

/// Wait until `path` exists, or say the fixture never became ready.
#[cfg(unix)]
fn wait_until_ready(path: &Path, bound: Duration) -> Result<(), String> {
    let waiting = Instant::now();
    while !path.exists() {
        if waiting.elapsed() >= bound {
            return Err(format!(
                "fixture not ready within {}ms: {} never appeared",
                bound.as_millis(),
                path.display()
            ));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}

/// A child pipe that sends `done` its name when dropped, which its reader
/// thread does as it ends.
#[cfg(unix)]
struct Watched {
    pipe: Pipe,
    name: String,
    done: Sender<String>,
}

#[cfg(unix)]
impl Read for Watched {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.pipe.read(buf)
    }
}

#[cfg(unix)]
impl Drop for Watched {
    fn drop(&mut self) {
        let _ = self.done.send(std::mem::take(&mut self.name));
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

/// What a row's run left behind once its fixture was ready.
#[cfg(unix)]
struct Ended {
    /// The failure or drop note; `None` when the run passed silently.
    note: Option<String>,
    /// How long the ending step took.
    took: Duration,
    /// Where this run's two readers say they ended.
    readers: Receiver<String>,
}

/// Spawn the row's fixture, wait for its descendant to hold the pipes, then
/// end the run as `ending` says. A deadline counts from that readiness.
#[cfg(unix)]
fn end_run(ending: Ending, dir: &Path, path: &'static str) -> Result<Ended, String> {
    let tail = match ending {
        Ending::Exits => "exit 0",
        Ending::Overruns(_) | Ending::Dropped => "exec sleep 60",
    };
    let (done, readers) = mpsc::channel();
    let mut spawned = spawn_piped(lingering_child(tail, dir), path, |name, pipe| {
        Box::new(Watched {
            pipe,
            name: name.to_owned(),
            done: done.clone(),
        })
    });
    drop(done);
    let (sender, notes) = mpsc::channel();
    spawned.report = Box::new(move |note| {
        let _ = sender.send(note.to_owned());
    });
    wait_until_ready(&dir.join("ready"), READY_BOUND)?;
    let (note, took) = match ending {
        Ending::Exits => wait_out(spawned, Duration::from_mins(1)),
        Ending::Overruns(deadline) => wait_out(spawned, deadline),
        Ending::Dropped => {
            let dropping = Instant::now();
            drop(spawned);
            (notes.try_recv().ok(), dropping.elapsed())
        }
    };
    Ok(Ended {
        note,
        took,
        readers,
    })
}

/// Finish `spawned`, returning its failure text, if any, and how long it took.
#[cfg(unix)]
fn wait_out(spawned: Spawned, deadline: Duration) -> (Option<String>, Duration) {
    let started = Instant::now();
    let failure = run_panics(|| drop(finish(spawned, deadline)));
    (failure, started.elapsed())
}

/// Wait until both of a run's pipe wrappers have been dropped by their
/// readers, naming those that were.
#[cfg(unix)]
fn readers_finished(readers: &Receiver<String>, bound: Duration) -> Result<(), String> {
    let until = Instant::now() + bound;
    let mut finished = Vec::new();
    while finished.len() < 2 {
        let left = until.saturating_duration_since(Instant::now());
        match readers.recv_timeout(left) {
            Ok(name) => finished.push(name),
            Err(RecvTimeoutError::Timeout) => {
                return Err(format!(
                    "this run's pipe wrappers were not both dropped within {}ms; dropped: {finished:?}",
                    bound.as_millis()
                ));
            }
            Err(RecvTimeoutError::Disconnected) => {
                return Err(format!(
                    "this run's pipes were let go without their readers reporting; \
                     finished: {finished:?}"
                ));
            }
        }
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn a_descendant_holding_the_child_pipes_fails_the_run_within_a_bound() {
    // Arrange: each row's child leaves a descendant holding both pipes for
    // longer than the row may take, so only a bounded drain meets the bound.
    // The bound covers the whole run from readiness for the exit and
    // deadline rows, and the drop alone for the drop row.
    const RUN_BOUND: Duration = Duration::from_secs(3);
    const DROP_BOUND: Duration = Duration::from_millis(500);
    assert!(DRAIN_GRACE + Duration::from_millis(500) * 2 < RUN_BOUND);
    assert!(RUN_BOUND * 2 <= Duration::from_secs(DESCENDANT_SECS));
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
        std::thread::spawn(move || {
            // Act
            let ended = run_panics(|| {
                let _ = sender.send(end_run(ending, &row_dir, row));
            });
            if let Some(why) = ended {
                eprintln!("{row}: {why}");
            }
        });
        pending.push(outcome);
    }

    // Assert
    let wait_bound = READY_BOUND + RUN_BOUND + Duration::from_secs(10);
    let lifetime = Duration::from_secs(DESCENDANT_SECS + 10);
    for (outcome, (row, _, bound, names)) in pending.into_iter().zip(rows) {
        let ended = outcome
            .recv_timeout(wait_bound)
            .unwrap_or_else(|_| panic!("{row}: never returned"))
            .unwrap_or_else(|why| panic!("{row}: {why}"));
        assert!(
            ended.took < bound,
            "{row}: took {:?}, past {bound:?}",
            ended.took
        );
        let text = ended
            .note
            .unwrap_or_else(|| panic!("{row}: ended without naming the held pipes"));
        for name in names {
            assert!(text.contains(name), "{row}: does not name {name:?}: {text}");
        }
        if let Err(why) = readers_finished(&ended.readers, lifetime) {
            panic!("{row}: {why}");
        }
    }
}

/// A child pipe that fails instead of reading, or instead of reporting end
/// of file once its output is read.
#[cfg(unix)]
struct FailingPipe {
    pipe: Pipe,
    after_output: bool,
}

#[cfg(unix)]
impl Read for FailingPipe {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let read = if self.after_output {
            self.pipe.read(buf)?
        } else {
            0
        };
        if read == 0 {
            return Err(std::io::Error::other("synthetic read failure"));
        }
        Ok(read)
    }
}

#[cfg(unix)]
#[test]
fn a_pipe_read_error_fails_the_run_and_names_the_pipe() {
    // Arrange: a child that prints a passing summary on stdout and a line on
    // stderr; each row breaks at most one pipe's reader.
    const SCRIPT: &str = "printf 'routectl-test-child-passed\\ntest result: ok. 1 passed;\\n'; \
                          printf 'child stderr\\n' >&2";
    let rows: [(&str, Option<(&str, bool)>); 4] = [
        ("no pipe fails", None),
        ("stdout fails before any output", Some(("stdout", false))),
        (
            "stdout fails after a passing summary",
            Some(("stdout", true)),
        ),
        ("stderr fails after its output", Some(("stderr", true))),
    ];
    for (row, broken) in rows {
        let spawned = spawn_piped(fixture_shell(SCRIPT), row, |name, pipe| match broken {
            Some((pipe_name, after_output)) if pipe_name == name => {
                Box::new(FailingPipe { pipe, after_output })
            }
            _ => pipe,
        });

        // Act
        let failure = run_panics(|| drop(finish(spawned, Duration::from_mins(1))));

        // Assert
        match (broken, failure) {
            (None, None) => {}
            (None, Some(failure)) => panic!("{row}: the run failed: {failure}"),
            (Some(_), None) => panic!("{row}: a read error passed the run"),
            (Some((pipe_name, _)), Some(failure)) => {
                let named =
                    format!("reading the {row} child's {pipe_name} failed: synthetic read failure");
                assert!(failure.contains(&named), "{row}: {failure}");
            }
        }
    }
}

/// Run `body`, returning its panic text if it panicked.
#[cfg(unix)]
fn run_panics(body: impl FnOnce()) -> Option<String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(body))
        .err()
        .map(|panic| panic_text(&*panic))
}

#[cfg(unix)]
fn panic_text(panic: &(dyn std::any::Any + Send)) -> String {
    panic
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| panic.downcast_ref::<&str>().map(|text| (*text).to_owned()))
        .unwrap_or_default()
}
