use std::ffi::OsStr;
use std::path::Path;

use super::Reader;
use super::{CONFIG_SUBDIR, MARKER_FILE, check_child_env};
#[cfg(unix)]
use super::{DRAIN_GRACE, Pipe, Spawned, finish, spawn_piped};
use std::cell::RefCell;
#[cfg(unix)]
use std::io::Read;
#[cfg(unix)]
use std::sync::mpsc::{self, Receiver, Sender};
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

std::thread_local! {
    /// Where the runner hands the reader threads it detaches on this thread,
    /// while a [`KeepDetached`] is installed here.
    static DETACHED: RefCell<Option<Vec<Reader>>> = const { RefCell::new(None) };
}

/// Keep a reader thread the runner detached, when this thread collects
/// them; otherwise drop it, detaching it as the runner does outside tests.
pub(super) fn keep_detached(reader: Reader) {
    DETACHED.with_borrow_mut(|kept| match kept {
        Some(kept) => kept.push(reader),
        None => drop(reader),
    });
}

/// Collects the reader threads the runner detaches on this thread until it
/// is taken or dropped, then restores whatever collected before it.
#[cfg(unix)]
struct KeepDetached {
    previous: Option<Vec<Reader>>,
}

#[cfg(unix)]
impl KeepDetached {
    fn install() -> Self {
        Self {
            previous: DETACHED.replace(Some(Vec::new())),
        }
    }

    fn take(self) -> Vec<Reader> {
        DETACHED.with_borrow_mut(|kept| kept.take().unwrap_or_default())
    }
}

#[cfg(unix)]
impl Drop for KeepDetached {
    fn drop(&mut self) {
        let _ = DETACHED.replace(self.previous.take());
    }
}

/// Marks this module's fixture processes, so a leftover one can be found by
/// its command line.
#[cfg(unix)]
const FIXTURE_MARKER: &str = "routectl-testkit-drain-fixture";

/// How long a fixture descendant holds the child's pipes when nothing
/// releases it: a cleanup backstop only, far past every bound a row waits
/// under, so no row's outcome depends on it.
#[cfg(unix)]
const BACKSTOP_SECS: u64 = 300;

/// How long a row waits for its fixture descendant to signal readiness.
/// Separate from any runner deadline, which starts only once it has.
#[cfg(unix)]
const READY_BOUND: Duration = Duration::from_mins(1);

/// How long a run's readers may take to exit once its descendant is
/// released. The descendant checks for release about once a second.
#[cfg(unix)]
const EXIT_BOUND: Duration = Duration::from_secs(30);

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
/// `tail`. The descendant creates `<dir>/ready`, then holds the pipes until
/// `<dir>/release` exists, `<dir>/ready` is gone (the row's scratch folder
/// was removed, possibly right after the release was written), or
/// [`BACKSTOP_SECS`] have passed.
#[cfg(unix)]
fn lingering_child(tail: &str, dir: &Path) -> std::process::Command {
    let script = format!(
        "sh -c ': > \"$1\"; n=0; while [ -e \"$1\" ] && [ ! -e \"$2\" ] && [ \"$n\" -lt {BACKSTOP_SECS} ]; \
         do sleep 1; n=$((n + 1)); done' {FIXTURE_MARKER} \"$1\" \"$2\" & {tail}"
    );
    let mut command = fixture_shell(&script);
    command.args([dir.join("ready"), dir.join("release")]);
    command
}

/// Lets a [`lingering_child`] descendant end: on [`Release::now`], or when
/// dropped, so a failing or panicking row still lets it go.
#[cfg(unix)]
struct Release {
    path: std::path::PathBuf,
}

#[cfg(unix)]
impl Release {
    fn for_dir(dir: &Path) -> Self {
        Self {
            path: dir.join("release"),
        }
    }

    fn now(self) {
        drop(self);
    }
}

#[cfg(unix)]
impl Drop for Release {
    fn drop(&mut self) {
        if let Err(why) = std::fs::write(&self.path, b"") {
            eprintln!("release the fixture at {}: {why}", self.path.display());
        }
    }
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
    /// The reader threads this run detached instead of joining.
    readers: Vec<Reader>,
    /// Still holding the descendant, which keeps both pipes open.
    release: Release,
}

/// Spawn the row's fixture, wait for its descendant to hold the pipes and
/// then for `late`, and end the run as `ending` says. A deadline counts from
/// then. The descendant holds the pipes until the returned release is used
/// or dropped, and is released on any early return or panic.
#[cfg(unix)]
fn end_run(
    ending: Ending,
    late: Duration,
    dir: &Path,
    path: &'static str,
) -> Result<Ended, String> {
    let tail = match ending {
        Ending::Exits => "exit 0",
        Ending::Overruns(_) | Ending::Dropped => "exec sleep 60",
    };
    let release = Release::for_dir(dir);
    let detached = KeepDetached::install();
    let mut spawned = spawn_piped(lingering_child(tail, dir), path, |_, pipe| pipe);
    let (sender, notes) = mpsc::channel();
    spawned.report = Box::new(move |note| {
        let _ = sender.send(note.to_owned());
    });
    wait_until_ready(&dir.join("ready"), READY_BOUND)?;
    std::thread::sleep(late);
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
        readers: detached.take(),
        release,
    })
}

/// Finish `spawned`, returning its failure text, if any, and how long it took.
#[cfg(unix)]
fn wait_out(spawned: Spawned, deadline: Duration) -> (Option<String>, Duration) {
    let started = Instant::now();
    let failure = run_panics(|| drop(finish(spawned, deadline)));
    (failure, started.elapsed())
}

/// Wait until both of a run's reader threads have finished, then join them.
/// Leaves `readers` in place when they do not all finish within `bound`.
#[cfg(unix)]
fn readers_exited(readers: &mut Vec<Reader>, bound: Duration) -> Result<(), String> {
    let mut names: Vec<_> = readers
        .iter()
        .map(|reader| reader.thread().name())
        .collect();
    names.sort_unstable();
    if names != [Some("test-child-stderr"), Some("test-child-stdout")] {
        return Err(format!(
            "this run detached the readers {names:?}, not its two"
        ));
    }
    let until = Instant::now() + bound;
    while !readers.iter().all(Reader::is_finished) {
        if Instant::now() >= until {
            let running = readers
                .iter()
                .filter(|reader| !reader.is_finished())
                .count();
            return Err(format!(
                "{running} of this run's reader threads did not exit within {}ms",
                bound.as_millis()
            ));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    for reader in readers.drain(..) {
        reader
            .join()
            .map_err(|panic| format!("a reader thread panicked: {}", panic_text(&*panic)))?
            .map_err(|why| format!("a reader thread failed to read: {why}"))?;
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn a_descendant_holding_the_child_pipes_fails_the_run_within_a_bound() {
    // Arrange: each row's child leaves a descendant holding both pipes until
    // the row releases it, so only a bounded drain meets the bound. The bound
    // covers the whole run from readiness for the exit and deadline rows, and
    // the drop alone for the drop row. One row starts its deadline long after
    // readiness, as a heavily loaded machine might.
    const RUN_BOUND: Duration = Duration::from_secs(3);
    const DROP_BOUND: Duration = Duration::from_millis(500);
    const LATE: Duration = Duration::from_secs(7);
    assert!(DRAIN_GRACE + Duration::from_millis(500) * 2 < RUN_BOUND);
    let wait_bound = READY_BOUND + LATE + RUN_BOUND + Duration::from_secs(10);
    let rows: [(&str, Ending, Duration, Duration, &[&str]); 4] = [
        (
            "child exits",
            Ending::Exits,
            Duration::ZERO,
            RUN_BOUND,
            &["the child exits child still holds its stdout and stderr open"],
        ),
        (
            "child overruns its deadline",
            Ending::Overruns(Duration::from_millis(500)),
            Duration::ZERO,
            RUN_BOUND,
            &["did not finish within 500ms and was killed", "still holds"],
        ),
        (
            "child overruns a deadline started late",
            Ending::Overruns(Duration::from_millis(500)),
            LATE,
            RUN_BOUND,
            &["did not finish within 500ms and was killed", "still holds"],
        ),
        (
            "run dropped",
            Ending::Dropped,
            Duration::ZERO,
            DROP_BOUND,
            &["the run dropped child was dropped before its stdout and stderr"],
        ),
    ];
    let released_by = wait_bound + EXIT_BOUND * u32::try_from(rows.len()).expect("few rows");
    assert!(released_by < Duration::from_secs(BACKSTOP_SECS));
    let dir = tempfile::tempdir().expect("tempdir");
    let mut pending = Vec::new();
    for (row, ending, late, _, _) in rows {
        let row_dir = dir.path().join(row.replace(' ', "-"));
        std::fs::create_dir(&row_dir).expect("row dir");
        let (sender, outcome) = mpsc::channel();
        std::thread::spawn(move || {
            // Act
            let ended = run_panics(|| {
                let _ = sender.send(end_run(ending, late, &row_dir, row));
            });
            if let Some(why) = ended {
                eprintln!("{row}: {why}");
            }
        });
        pending.push(outcome);
    }

    // Assert
    for (outcome, (row, _, _, bound, names)) in pending.into_iter().zip(rows) {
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
        let mut readers = ended.readers;
        assert!(
            !readers.iter().any(Reader::is_finished),
            "{row}: a reader exited before its descendant was released"
        );
        ended.release.now();
        if let Err(why) = readers_exited(&mut readers, EXIT_BOUND) {
            panic!("{row}: {why}");
        }
    }
}

#[cfg(unix)]
#[test]
fn a_row_that_panics_still_releases_its_descendant() {
    // Arrange: one row keeps its scratch folder past the failure; the other
    // removes it while unwinding, right after the release is written.
    let rows = [("scratch kept", false), ("scratch removed", true)];
    for (row, removed) in rows {
        let kept_dir = tempfile::tempdir().expect("tempdir");
        let (sender, kept) = mpsc::channel();

        // Act: the row fails while its descendant still holds the pipes.
        let failure = run_panics(|| {
            let own_dir = removed.then(|| tempfile::tempdir().expect("tempdir"));
            let dir = own_dir.as_ref().map_or(kept_dir.path(), |own| own.path());
            let ended = end_run(Ending::Dropped, Duration::ZERO, dir, "panicking row")
                .unwrap_or_else(|why| panic!("{why}"));
            sender.send(ended.readers).expect("keep the readers");
            panic!("synthetic row failure");
        });

        // Assert
        assert_eq!(failure.as_deref(), Some("synthetic row failure"), "{row}");
        let mut readers = kept.try_recv().expect("the row reached its failure");
        if let Err(why) = readers_exited(&mut readers, EXIT_BOUND) {
            panic!("{row}: {why}");
        }
    }
}

/// A child pipe that, once its reader thread drops it, keeps that thread
/// running until `gate` opens or [`EXIT_BOUND`] passes.
#[cfg(unix)]
struct HeldAfterDrop {
    pipe: Option<Pipe>,
    dropped: Sender<String>,
    gate: Receiver<()>,
}

#[cfg(unix)]
impl Read for HeldAfterDrop {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.pipe.as_mut().expect("a live pipe").read(buf)
    }
}

#[cfg(unix)]
impl Drop for HeldAfterDrop {
    fn drop(&mut self) {
        drop(self.pipe.take());
        let _ = self.dropped.send("dropped".to_owned());
        let _ = self.gate.recv_timeout(EXIT_BOUND);
    }
}

#[cfg(unix)]
#[test]
fn a_reader_still_running_after_its_pipe_is_dropped_is_not_counted_as_exited() {
    // Arrange: both pipe wrappers are dropped at end of file, and their
    // reader threads then stay alive until the gates open.
    let (dropped, wrappers) = mpsc::channel();
    let gates = RefCell::new(Vec::new());
    let detached = KeepDetached::install();
    let mut spawned = spawn_piped(fixture_shell("exit 0"), "held reader", |_, pipe| {
        let (open, gate) = mpsc::channel::<()>();
        gates.borrow_mut().push(open);
        Box::new(HeldAfterDrop {
            pipe: Some(pipe),
            dropped: dropped.clone(),
            gate,
        })
    });
    drop(dropped);
    spawned.report = Box::new(|_| {});
    drop(spawned);
    let mut readers = detached.take();
    for _ in 0..2 {
        wrappers
            .recv_timeout(EXIT_BOUND)
            .expect("both pipe wrappers dropped at end of file");
    }

    // Act
    let while_held = readers_exited(&mut readers, Duration::from_millis(300));
    drop(gates);
    let once_open = readers_exited(&mut readers, EXIT_BOUND);

    // Assert
    assert!(
        while_held.is_err(),
        "readers still running after their pipes were dropped counted as exited"
    );
    assert_eq!(once_open, Ok(()));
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
