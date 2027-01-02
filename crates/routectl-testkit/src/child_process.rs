//! Run one test's body in a child copy of the current test binary whose
//! environment is built at spawn, so a case that reads per-user file
//! locations sees only its own scratch tree and the parent process never
//! changes its own environment. Works from any crate's `#[cfg(test)]` code
//! or integration test binary.

use std::ffi::OsStr;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Names the test a child runs (its full path below the crate). A process
/// that has it runs a body instead of spawning only after
/// [`check_child_env`] accepts the rest of its environment.
const CHILD_ENV: &str = "ROUTECTL_TEST_CHILD";

/// The scratch root the parent created for its child. The child's
/// `XDG_CONFIG_HOME` is [`CONFIG_SUBDIR`] under it and [`MARKER_FILE`] in it
/// holds the [`CHILD_ENV`] value, so an inherited marker alone never makes a
/// process run a body.
const SCRATCH_ENV: &str = "ROUTECTL_TEST_CHILD_SCRATCH";

const CONFIG_SUBDIR: &str = "config";
const MARKER_FILE: &str = "child-marker";

/// Printed by a child after its body returned. libtest exits 0 on an empty
/// selection, so the marker is what proves the body actually ran.
const CHILD_PASSED: &str = "routectl-test-child-passed";

/// How long a parent waits for its child before killing it. Generous because
/// the child shares the machine with a full parallel run of this binary.
const CHILD_DEADLINE: Duration = Duration::from_mins(5);

/// How long the pipe readers may take to reach end of file once the child
/// has exited or been killed. Past it a descendant still holds a pipe, and
/// waiting longer could wait forever. Shorter in this crate's own tests so a
/// fixture descendant can outlive it without slowing the suite.
const DRAIN_GRACE: Duration = if cfg!(test) {
    Duration::from_secs(1)
} else {
    Duration::from_secs(5)
};

/// The only inherited variables: what the test binary itself needs to start,
/// find its temp dir and report a failure. Everything else (credentials,
/// proxies, config and cookie overrides, log and trace knobs, a sibling's
/// transient value) is cleared.
const INHERITED: &[&str] = &[
    "PATH",
    "TMPDIR",
    "TMP",
    "TEMP",
    "TZ",
    "RUST_BACKTRACE",
    "LLVM_PROFILE_FILE",
    "LD_LIBRARY_PATH",
    "DYLD_FALLBACK_LIBRARY_PATH",
    "SYSTEMROOT",
    "WINDIR",
];

/// True inside a child this module spawned. Panics when `CHILD_ENV` is set
/// but the process is not such a child, rather than letting the caller take
/// either branch.
pub fn is_child() -> bool {
    child_config_home().is_some()
}

/// The scratch config home when this process is a child this module spawned,
/// `None` when [`CHILD_ENV`] is unset. Any other state panics.
fn child_config_home() -> Option<PathBuf> {
    let named = std::env::var_os(CHILD_ENV)?;
    let checked = check_child_env(
        &named,
        std::env::var_os(SCRATCH_ENV).as_deref(),
        std::env::var_os("XDG_CONFIG_HOME").as_deref(),
        &std::env::temp_dir(),
    );
    Some(checked.unwrap_or_else(|why| {
        panic!(
            "{CHILD_ENV} is set to {}, but this process is not a child \
             spawned by the child_process helper ({why}); unset it and rerun",
            named.display()
        )
    }))
}

fn check_child_env(
    named: &OsStr,
    scratch: Option<&OsStr>,
    config_home: Option<&OsStr>,
    temp_dir: &Path,
) -> Result<PathBuf, String> {
    let scratch = PathBuf::from(scratch.ok_or(format!("{SCRATCH_ENV} is unset"))?);
    let config_home = PathBuf::from(config_home.ok_or("XDG_CONFIG_HOME is unset")?);
    if config_home != scratch.join(CONFIG_SUBDIR) {
        return Err(format!(
            "XDG_CONFIG_HOME {} is not the scratch config folder",
            config_home.display()
        ));
    }
    let temp_root = temp_dir
        .canonicalize()
        .map_err(|why| format!("resolve the temp dir: {why}"))?;
    let resolved = scratch
        .canonicalize()
        .map_err(|why| format!("resolve {}: {why}", scratch.display()))?;
    if !resolved.starts_with(&temp_root) {
        return Err(format!(
            "{} is not under the temp dir {}",
            scratch.display(),
            temp_root.display()
        ));
    }
    let marker = std::fs::read(resolved.join(MARKER_FILE))
        .map_err(|why| format!("read the scratch marker file: {why}"))?;
    if marker != named.as_encoded_bytes() {
        return Err("the scratch marker file names a different test".into());
    }
    Ok(config_home)
}

/// Run `body` over a fresh scratch config home in a child of this test
/// binary, or, inside that child, run it here. `module` is the caller's
/// `module_path!()` and `test` its own function name, which together select
/// exactly that test in the child. The child sees `XDG_CONFIG_HOME` at a
/// fresh folder under the scratch root, `HOME` and `USERPROFILE` at a folder
/// under that, `extra_env`, and only the `INHERITED` variables beyond those.
pub fn in_child(module: &str, test: &str, extra_env: &[(&str, String)], body: impl FnOnce(&Path)) {
    let path = libtest_path(module, test);
    if let Some(home) = child_config_home() {
        let named = std::env::var_os(CHILD_ENV).unwrap_or_default();
        assert!(
            named == path.as_str(),
            "this child was spawned for {}, not for {path}",
            named.display()
        );
        body(&home);
        // libtest has already printed `test <name> ... ` without a newline.
        println!("\n{CHILD_PASSED}");
        return;
    }
    let scratch = tempfile::tempdir().expect("scratch root");
    let config_home = scratch.path().join(CONFIG_SUBDIR);
    std::fs::create_dir(&config_home).expect("scratch config home");
    std::fs::write(scratch.path().join(MARKER_FILE), &path).expect("scratch marker file");
    let run = spawn_and_wait(
        child_command(&path, scratch.path(), extra_env),
        &path,
        CHILD_DEADLINE,
    );
    assert!(
        run.status.success()
            && run.stdout.lines().any(|line| line == CHILD_PASSED)
            && run.stdout.contains("test result: ok. 1 passed;"),
        "the {path} child must pass and print its marker; status {}\n\
         --- child stdout ---\n{}\n--- child stderr ---\n{}",
        run.status,
        run.stdout,
        run.stderr
    );
}

/// The libtest name of `test` in the module whose `module_path!()` is
/// `module`: libtest leaves out the crate name, so a test at a crate root is
/// named by its function name alone.
fn libtest_path(module: &str, test: &str) -> String {
    match module.split_once("::") {
        Some((_crate, rest)) => format!("{rest}::{test}"),
        None => test.to_owned(),
    }
}

fn child_command(path: &str, scratch: &Path, extra_env: &[(&str, String)]) -> Command {
    let program = std::env::current_exe().expect("the running test binary");
    let mut command = Command::new(program);
    command
        .args([path, "--exact", "--nocapture", "--test-threads=1"])
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for key in INHERITED {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    let config_home = scratch.join(CONFIG_SUBDIR);
    let home = config_home.join("home");
    command
        .env(CHILD_ENV, path)
        .env(SCRATCH_ENV, scratch)
        .env("XDG_CONFIG_HOME", &config_home)
        .env("HOME", &home)
        .env("USERPROFILE", &home);
    for (key, value) in extra_env {
        command.env(key, value);
    }
    command
}

struct ChildRun {
    status: ExitStatus,
    stdout: String,
    stderr: String,
}

/// A pipe reader's thread: the pipe's text, or the error that ended the read.
type Reader = JoinHandle<std::io::Result<String>>;

/// What one pipe reader yielded by the time the run stopped waiting for it.
enum Drained {
    Read(String),
    Failed(std::io::Error),
    Lingering,
}

impl Drained {
    fn into_text(self) -> String {
        match self {
            Self::Read(text) => text,
            Self::Failed(_) | Self::Lingering => String::new(),
        }
    }

    fn shown(&self) -> &str {
        match self {
            Self::Read(text) => text,
            Self::Failed(_) => "<read failed>",
            Self::Lingering => "<truncated>",
        }
    }
}

/// A spawned child and the readers draining its pipes. Dropping it kills the
/// child if it is still running and reaps it, without waiting on the
/// readers: a reader that has not reached end of file is left to end once
/// the last holder of its pipe closes it, and `report` is given a note
/// naming the test and the pipe. The drop never panics.
struct Spawned {
    path: String,
    child: Child,
    stdout: Option<Reader>,
    stderr: Option<Reader>,
    report: Box<dyn FnMut(&str) + Send>,
}

impl Drop for Spawned {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let readers = [
            ("stdout", self.stdout.take()),
            ("stderr", self.stderr.take()),
        ];
        let open: Vec<&str> = readers
            .iter()
            .filter(|(_, reader)| reader.as_ref().is_some_and(|reader| !reader.is_finished()))
            .map(|(name, _)| *name)
            .collect();
        if !open.is_empty() {
            let note = format!(
                "the {} child was dropped before its {} reached end of file; \
                 a descendant may still hold them, output discarded",
                self.path,
                open.join(" and ")
            );
            (self.report)(&note);
        }
        #[cfg(test)]
        for (_, reader) in readers {
            if let Some(reader) = reader {
                tests::keep_detached(reader);
            }
        }
    }
}

fn write_to_stderr(note: &str) {
    let _ = writeln!(std::io::stderr(), "{note}");
}

/// A child's pipe as its reader thread sees it.
type Pipe = Box<dyn Read + Send>;

/// Spawn `command` with both pipes drained by reader threads.
fn spawn(command: Command, path: &str) -> Spawned {
    spawn_piped(command, path, |_, pipe| pipe)
}

/// [`spawn`], handing each pipe and its name through `wrap` before its
/// reader starts.
fn spawn_piped(mut command: Command, path: &str, wrap: impl Fn(&str, Pipe) -> Pipe) -> Spawned {
    let child = command
        .spawn()
        .unwrap_or_else(|why| panic!("spawn the {path} child: {why}"));
    let mut spawned = Spawned {
        path: path.to_owned(),
        child,
        stdout: None,
        stderr: None,
        report: Box::new(write_to_stderr),
    };
    let stdout = spawned.child.stdout.take().expect("piped stdout");
    let stdout = wrap("stdout", Box::new(stdout));
    spawned.stdout = Some(drain(stdout, "stdout").expect("start the stdout reader"));
    let stderr = spawned.child.stderr.take().expect("piped stderr");
    let stderr = wrap("stderr", Box::new(stderr));
    spawned.stderr = Some(drain(stderr, "stderr").expect("start the stderr reader"));
    spawned
}

/// Run `command` to completion, killing it once `deadline` passes. Fails
/// as [`finish`] does.
fn spawn_and_wait(command: Command, path: &str, deadline: Duration) -> ChildRun {
    finish(spawn(command, path), deadline)
}

/// Wait for a spawned child, killing it once `deadline` passes from this
/// call. Fails when the child was killed, or when either pipe failed to read
/// or did not reach end of file within [`DRAIN_GRACE`] of the child ending.
fn finish(mut spawned: Spawned, deadline: Duration) -> ChildRun {
    let path = spawned.path.clone();
    let started = Instant::now();
    let finished = loop {
        if let Some(status) = spawned.child.try_wait().expect("poll the child") {
            break Some(status);
        }
        if started.elapsed() >= deadline {
            break None;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let status = finished.unwrap_or_else(|| {
        let _ = spawned.child.kill();
        spawned.child.wait().expect("reap the killed child")
    });
    let drained = Instant::now() + DRAIN_GRACE;
    let stdout = join_reader(spawned.stdout.take(), drained);
    let stderr = join_reader(spawned.stderr.take(), drained);
    let killed = finished.is_none().then_some(deadline);
    if let Some(failure) = run_failure(&path, killed, &[("stdout", &stdout), ("stderr", &stderr)]) {
        panic!("{failure}");
    }
    ChildRun {
        status,
        stdout: stdout.into_text(),
        stderr: stderr.into_text(),
    }
}

/// Why a run fails, or `None` when the child finished in time and both pipes
/// read to end of file. `killed` is the deadline the child overran.
fn run_failure(path: &str, killed: Option<Duration>, pipes: &[(&str, &Drained)]) -> Option<String> {
    let mut failure = String::new();
    if let Some(deadline) = killed {
        failure += &format!(
            "the {path} child did not finish within {}ms and was killed\n",
            deadline.as_millis()
        );
    }
    let lingering: Vec<&str> = pipes
        .iter()
        .filter(|(_, drained)| matches!(drained, Drained::Lingering))
        .map(|(name, _)| *name)
        .collect();
    failure += &lingering_note(path, &lingering);
    for (name, drained) in pipes {
        if let Drained::Failed(why) = drained {
            failure += &format!("reading the {path} child's {name} failed: {why}\n");
        }
    }
    if failure.is_empty() {
        return None;
    }
    for (name, drained) in pipes {
        failure += &format!("--- child {name} ---\n{}\n", drained.shown());
    }
    Some(failure)
}

fn lingering_note(path: &str, lingering: &[&str]) -> String {
    if lingering.is_empty() {
        return String::new();
    }
    format!(
        "a descendant of the {path} child still holds its {} open {}ms after \
         the child ended; output truncated\n",
        lingering.join(" and "),
        DRAIN_GRACE.as_millis()
    )
}

/// What the reader yielded, or [`Drained::Lingering`] when it has not
/// reached end of file by `deadline`. An unfinished reader is detached: it
/// ends once the last holder of its pipe closes it.
fn join_reader(reader: Option<Reader>, deadline: Instant) -> Drained {
    let Some(reader) = finished_by(reader.expect("a started reader"), deadline) else {
        return Drained::Lingering;
    };
    match reader.join().expect("the reader thread") {
        Ok(text) => Drained::Read(text),
        Err(why) => Drained::Failed(why),
    }
}

fn finished_by(reader: Reader, deadline: Instant) -> Option<Reader> {
    while !reader.is_finished() {
        if Instant::now() >= deadline {
            #[cfg(test)]
            tests::keep_detached(reader);
            return None;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Some(reader)
}

fn drain(mut pipe: impl Read + Send + 'static, name: &str) -> std::io::Result<Reader> {
    std::thread::Builder::new()
        .name(format!("test-child-{name}"))
        .spawn(move || {
            let mut bytes = Vec::new();
            pipe.read_to_end(&mut bytes)?;
            Ok(String::from_utf8_lossy(&bytes).into_owned())
        })
}

#[cfg(test)]
#[path = "child_process_tests.rs"]
mod tests;
