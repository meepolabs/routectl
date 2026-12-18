//! Test-only: run one test's body in a child copy of the test binary whose
//! environment is built at spawn, so a case that reads per-user file
//! locations sees only its own scratch tree and the parent process never
//! changes its own environment.

use std::ffi::OsStr;
use std::io::Read;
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

/// True inside a child this module spawned. Panics when [`CHILD_ENV`] is set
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
            "{CHILD_ENV} is set to {named:?}, but this process is not a child \
             spawned by the test_child helper ({why}); unset it and rerun"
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

/// Drive `future` on a current-thread runtime, the flavor `#[tokio::test]`
/// builds by default.
pub fn current_thread<F: std::future::Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime")
        .block_on(future)
}

/// Run `body` over a fresh scratch config home in a child of this test
/// binary, or, inside that child, run it here. `module` is the caller's
/// `module_path!()` and `test` its own function name, which together select
/// exactly that test in the child. The child sees `XDG_CONFIG_HOME` at a
/// fresh folder under the scratch root, `HOME` and `USERPROFILE` at a folder
/// under that, `extra_env`, and only the [`INHERITED`] variables beyond those.
pub fn in_child(module: &str, test: &str, extra_env: &[(&str, String)], body: impl FnOnce(&Path)) {
    let module = module.split_once("::").map_or("", |(_crate, rest)| rest);
    let path = format!("{module}::{test}");
    if let Some(home) = child_config_home() {
        let named = std::env::var_os(CHILD_ENV).unwrap_or_default();
        assert!(
            named == path.as_str(),
            "this child was spawned for {named:?}, not for {path}"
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
    let run = spawn_and_wait(child_command(&path, scratch.path(), extra_env), &path);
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

/// A spawned child and the readers draining its pipes. Dropping it kills the
/// child if it is still running, reaps it, and joins every reader started, so
/// no exit from [`spawn_and_wait`], a panic included, leaves either behind.
struct Spawned {
    child: Child,
    stdout: Option<JoinHandle<String>>,
    stderr: Option<JoinHandle<String>>,
}

impl Drop for Spawned {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        for reader in [self.stdout.take(), self.stderr.take()]
            .into_iter()
            .flatten()
        {
            let _ = reader.join();
        }
    }
}

/// Run `command` to completion, killing it once [`CHILD_DEADLINE`] passes.
fn spawn_and_wait(mut command: Command, path: &str) -> ChildRun {
    let child = command
        .spawn()
        .unwrap_or_else(|why| panic!("spawn the {path} child: {why}"));
    let mut spawned = Spawned {
        child,
        stdout: None,
        stderr: None,
    };
    let stdout = spawned.child.stdout.take().expect("piped stdout");
    spawned.stdout = Some(drain(stdout, "stdout").expect("start the stdout reader"));
    let stderr = spawned.child.stderr.take().expect("piped stderr");
    spawned.stderr = Some(drain(stderr, "stderr").expect("start the stderr reader"));
    let started = Instant::now();
    let finished = loop {
        if let Some(status) = spawned.child.try_wait().expect("poll the child") {
            break Some(status);
        }
        if started.elapsed() >= CHILD_DEADLINE {
            break None;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let status = finished.unwrap_or_else(|| {
        let _ = spawned.child.kill();
        spawned.child.wait().expect("reap the killed child")
    });
    let run = ChildRun {
        status,
        stdout: join_reader(spawned.stdout.take()),
        stderr: join_reader(spawned.stderr.take()),
    };
    assert!(
        finished.is_some(),
        "the {path} child did not finish within {}s and was killed\n\
         --- child stdout ---\n{}\n--- child stderr ---\n{}",
        CHILD_DEADLINE.as_secs(),
        run.stdout,
        run.stderr
    );
    run
}

fn join_reader(reader: Option<JoinHandle<String>>) -> String {
    reader
        .expect("a started reader")
        .join()
        .expect("the reader thread")
}

fn drain(mut pipe: impl Read + Send + 'static, name: &str) -> std::io::Result<JoinHandle<String>> {
    std::thread::Builder::new()
        .name(format!("test-child-{name}"))
        .spawn(move || {
            let mut bytes = Vec::new();
            let _ = pipe.read_to_end(&mut bytes);
            String::from_utf8_lossy(&bytes).into_owned()
        })
}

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
