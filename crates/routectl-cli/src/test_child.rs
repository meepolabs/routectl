//! Test-only: run one test's body in a child copy of the test binary whose
//! environment is built at spawn, so a case that reads per-user file
//! locations sees only its own scratch tree and the parent process never
//! changes its own environment.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

/// Names the test a child runs (its full path below the crate); its presence
/// is what makes the child run a body instead of spawning again.
const CHILD_ENV: &str = "ROUTECTL_TEST_CHILD";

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

/// True inside a child this module spawned.
pub fn is_child() -> bool {
    std::env::var_os(CHILD_ENV).is_some()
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
/// exactly that test in the child. The child sees `XDG_CONFIG_HOME` at the
/// scratch folder, `HOME` and `USERPROFILE` at a folder under it, `extra_env`,
/// and only the [`INHERITED`] variables beyond those.
pub fn in_child(module: &str, test: &str, extra_env: &[(&str, String)], body: impl FnOnce(&Path)) {
    let module = module.split_once("::").map_or("", |(_crate, rest)| rest);
    let path = format!("{module}::{test}");
    if let Some(named) = std::env::var_os(CHILD_ENV) {
        if named == path.as_str() {
            let home = PathBuf::from(std::env::var_os("XDG_CONFIG_HOME").expect("scratch XDG set"));
            body(&home);
            // libtest has already printed `test <name> ... ` without a newline.
            println!("\n{CHILD_PASSED}");
        }
        return;
    }
    let scratch = tempfile::tempdir().expect("scratch config home");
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
    let home = scratch.join("home");
    command
        .env(CHILD_ENV, path)
        .env("XDG_CONFIG_HOME", scratch)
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

/// Run `command` to completion, killing it once [`CHILD_DEADLINE`] passes.
fn spawn_and_wait(mut command: Command, path: &str) -> ChildRun {
    let mut child = command
        .spawn()
        .unwrap_or_else(|why| panic!("spawn the {path} child: {why}"));
    let stdout = drain(child.stdout.take().expect("piped stdout"));
    let stderr = drain(child.stderr.take().expect("piped stderr"));
    let started = Instant::now();
    let finished = loop {
        if let Some(status) = child.try_wait().expect("poll the child") {
            break Some(status);
        }
        if started.elapsed() >= CHILD_DEADLINE {
            break None;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let status = finished.unwrap_or_else(|| {
        let _ = child.kill();
        child.wait().expect("reap the killed child")
    });
    let run = ChildRun {
        status,
        stdout: stdout.join().expect("stdout reader"),
        stderr: stderr.join().expect("stderr reader"),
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

fn drain(mut pipe: impl Read + Send + 'static) -> std::thread::JoinHandle<String> {
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = pipe.read_to_end(&mut bytes);
        String::from_utf8_lossy(&bytes).into_owned()
    })
}
