//! The daemon's signal handling -- graceful shutdown on SIGTERM and the reload
//! trigger on SIGHUP -- driven against the REAL binary in a CHILD process.
//!
//! WHY A SEPARATE PROCESS. The properties under test need a real signal, and a
//! signal is a PROCESS-WIDE fact: sent from inside the unit-test binary it
//! reaches that binary, where SIGTERM's default disposition terminates every
//! test running in it -- reported as an exit code with no failing test name.
//! Working around that from inside (registering a handler, retaining a stream)
//! means the test must alter the disposition every other test in the process
//! inherits (SIGHUP's default disposition terminates the process the same way).
//! Signalling a child instead removes the hazard rather than managing it: this
//! parent never registers a signal handler and never touches its own
//! disposition, so nothing here can affect a sibling test.
//!
//! WHAT IT PINS. A shutdown that drains the usage writer while any producer
//! handle is still held waits out the writer's whole abandon deadline. The bound
//! below is far under that deadline and far over a healthy shutdown, so it fails
//! loudly on that ordering regression and on nothing else.
//!
//! Isolation: `HOME` and `XDG_CONFIG_HOME` are scoped to a fresh tempdir ON THE
//! CHILD ONLY, so the config, the usage ledger, and the catalog state all
//! resolve inside it and never touch the developer's real `~/.config/routectl`.

#[cfg(unix)]
use std::io::{BufRead, BufReader, Read};
use std::path::Path;
#[cfg(unix)]
use std::process::Child;
use std::process::{Command, Stdio};
#[cfg(unix)]
use std::sync::mpsc;
#[cfg(unix)]
use std::time::{Duration, Instant};

#[cfg(unix)]
use routectl_router::CURRENT_CONFIG_VERSION as CURRENT;

/// The real `routectl` binary under test, resolved by cargo for this crate.
const BIN: &str = env!("CARGO_BIN_EXE_routectl");

/// The ceiling the shutdown must beat.
///
/// Chosen against the two numbers that bracket it: the usage writer's own
/// drain-abandon deadline is 5s, and a healthy shutdown with nothing to wait
/// for completes in milliseconds. A regression that drains before releasing the
/// Router pays that full 5s, so at 4s this discriminates -- it is not a
/// generous no-hang backstop but the assertion itself.
#[cfg(unix)]
const SHUTDOWN_BUDGET: Duration = Duration::from_secs(4);

/// How long the parent waits for the child to exit before giving up, killing
/// it, and failing by name.
///
/// Deliberately above [`SHUTDOWN_BUDGET`]: a child that exceeds the budget but
/// still exits produces the precise "took too long" diagnosis, while this only
/// catches a child that never reacts at all.
#[cfg(unix)]
const EXIT_DEADLINE: Duration = Duration::from_secs(30);

/// How long the parent waits for the daemon to begin serving.
#[cfg(unix)]
const READY_DEADLINE: Duration = Duration::from_secs(30);

/// How long the parent waits for the daemon to log a delivered SIGHUP.
#[cfg(unix)]
const SIGHUP_LOG_DEADLINE: Duration = Duration::from_secs(10);

/// The line the daemon logs at info level for every SIGHUP it receives.
#[cfg(unix)]
const SIGHUP_LOG_LINE: &str = "SIGHUP received; triggering full config + credentials rescan";

/// A child `routectl serve` that is killed and reaped if the test leaves early.
///
/// Cleanup lives in `Drop` rather than at each exit path because a panicking
/// assertion is the case that matters: without it a failing run leaks a live
/// daemon holding a port for the rest of the suite. Both steps are required --
/// `kill` alone leaves a zombie, so the wait is what actually reaps it.
#[cfg(unix)]
struct ServeChild {
    child: Option<Child>,
}

/// Build the hermetic child command without inheriting config overrides.
fn serve_command(home: &Path, config: &Path) -> Command {
    let mut command = Command::new(BIN);
    command
        .arg("--config")
        .arg(config)
        .arg("serve")
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env_remove("ROUTECTL_CONFIG")
        // Quiet: the daemon's own logs are not the subject, and an unread
        // inherited pipe could fill and block it.
        .env("RUST_LOG", "error")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

#[cfg(unix)]
impl ServeChild {
    fn spawn(home: &Path, config: &Path, port: u16) -> Self {
        let child = serve_command(home, config)
            .spawn()
            .unwrap_or_else(|e| panic!("spawn {BIN} serve on port {port}: {e}"));
        Self { child: Some(child) }
    }

    fn id(&self) -> u32 {
        self.child.as_ref().expect("child is live").id()
    }

    /// Wait for exit under `deadline`, returning the status.
    ///
    /// Polls `try_wait` rather than blocking on `wait`: a blocking wait has no
    /// timeout, so a child that never exits would hang the suite instead of
    /// failing this test.
    fn wait_until(&mut self, deadline: Duration) -> Option<std::process::ExitStatus> {
        let child = self.child.as_mut().expect("child is live");
        let until = Instant::now() + deadline;
        while Instant::now() < until {
            match child.try_wait().expect("poll child") {
                Some(status) => return Some(status),
                None => std::thread::sleep(Duration::from_millis(5)),
            }
        }
        None
    }

    /// Hand the child's stderr to a reader thread that forwards it line by
    /// line, so the parent can wait for a specific line under a deadline and
    /// the pipe is drained continuously however much the child logs. The
    /// thread ends when the child's stderr closes, which `Drop` guarantees.
    fn stderr_lines(&mut self) -> mpsc::Receiver<String> {
        let stderr = self
            .child
            .as_mut()
            .expect("child is live")
            .stderr
            .take()
            .expect("stderr is piped and not yet taken");
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines() {
                let Ok(line) = line else { return };
                if tx.send(line).is_err() {
                    return;
                }
            }
        });
        rx
    }

    /// Whatever the child wrote to stderr, for a failure message.
    fn stderr(&mut self) -> String {
        let mut buf = String::new();
        if let Some(child) = self.child.as_mut()
            && let Some(mut err) = child.stderr.take()
        {
            let _ = err.read_to_string(&mut buf);
        }
        buf
    }
}

#[cfg(unix)]
impl Drop for ServeChild {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            // Already-exited is the normal path and reports an error here;
            // ignore it and reap either way.
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// A hermetic config directory with a serve config on `port`.
#[cfg(unix)]
fn hermetic_home(port: u16) -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().expect("tempdir");
    let config_dir = dir.path().join(".config").join("routectl");
    std::fs::create_dir_all(&config_dir).expect("mkdir config dir");
    let config_path = config_dir.join("config.toml");
    std::fs::write(
        &config_path,
        format!(
            "version = {CURRENT}\n\
             [server]\n\
             host = \"127.0.0.1\"\n\
             port = {port}\n"
        ),
    )
    .expect("write config");
    (dir, config_path)
}

/// A loopback port that was free a moment ago.
///
/// Bound and released to learn the number: the child binds it itself, so this
/// is inherently a window rather than a reservation -- which is why a failure
/// to serve is reported as such rather than silently retried.
#[cfg(unix)]
fn free_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    listener.local_addr().expect("bound address").port()
}

/// Whether `/health` answers with a success status.
///
/// A hand-rolled request over a plain socket rather than an HTTP client: the
/// crate's `reqwest` carries no blocking feature, and enabling one across the
/// whole graph to read nine bytes of status line would be a heavier dependency
/// change than this test warrants. Only the status line is parsed, which is all
/// readiness turns on.
#[cfg(unix)]
fn health_is_serving(port: u16) -> bool {
    use std::io::Write;

    let Ok(mut socket) = std::net::TcpStream::connect(("127.0.0.1", port)) else {
        return false;
    };
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("set read timeout");
    if socket
        .write_all(b"GET /health HTTP/1.0\r\nHost: 127.0.0.1\r\n\r\n")
        .is_err()
    {
        return false;
    }
    let mut response = String::new();
    if socket.read_to_string(&mut response).is_err() {
        return false;
    }
    response.starts_with("HTTP/1.1 200") || response.starts_with("HTTP/1.0 200")
}

/// Poll `/health` until the daemon serves it, or fail once `READY_DEADLINE`
/// elapses.
///
/// A readiness PROBE, not a sleep: it answers only once the whole boot sequence
/// has finished (writer started, Router published), which is the state the shutdown measurement needs. A child that
/// died during boot is detected here rather than mistaken for a slow start.
#[cfg(unix)]
fn await_serving(child: &mut ServeChild, port: u16) {
    let until = Instant::now() + READY_DEADLINE;
    while Instant::now() < until {
        if let Some(status) = child
            .child
            .as_mut()
            .expect("child is live")
            .try_wait()
            .expect("poll child")
        {
            panic!(
                "the daemon exited during startup with {status}; stderr:\n{}",
                child.stderr()
            );
        }
        if health_is_serving(port) {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("the daemon never began serving on port {port}");
}

/// The child must use the fixture even when the parent carries a config override.
#[test]
fn the_child_command_uses_only_the_explicit_fixture_config() {
    let home = Path::new("fixture-home");
    let config = Path::new("fixture-config.toml");
    let command = serve_command(home, config);
    let args = command.get_args().collect::<Vec<_>>();
    assert_eq!(
        args,
        [
            std::ffi::OsStr::new("--config"),
            config.as_os_str(),
            std::ffi::OsStr::new("serve"),
        ],
    );
    assert!(
        command
            .get_envs()
            .any(|(name, value)| name == "ROUTECTL_CONFIG" && value.is_none()),
        "the child command must remove any ambient ROUTECTL_CONFIG override",
    );
}

/// A real daemon must complete graceful shutdown far inside the usage writer's
/// drain-abandon deadline.
///
/// The regression this exists for: a producer clone of the writer's channel
/// still held when the drain starts leaves the drain waiting on a handle nothing
/// will use again, turning every shutdown into a multi-second stall. Measured end to
/// end on the shipped binary, from the signal to the process exit.
#[cfg(unix)]
#[test]
fn a_booted_daemon_shuts_down_well_inside_the_writer_abandon_deadline() {
    use nix::sys::signal::{Signal, kill};
    use nix::unistd::Pid;

    // Arrange: a hermetic daemon, serving.
    let port = free_port();
    let (home, config_path) = hermetic_home(port);
    let mut child = ServeChild::spawn(home.path(), &config_path, port);
    await_serving(&mut child, port);

    // Act: exactly one SIGTERM, to the CHILD's pid. The parent's own signal
    // disposition is never touched, so no sibling test is affected.
    let child_pid = Pid::from_raw(child.id() as i32);
    let signalled_at = Instant::now();
    kill(child_pid, Signal::SIGTERM).expect("SIGTERM the child");
    let status = child.wait_until(EXIT_DEADLINE);
    let elapsed = signalled_at.elapsed();

    // Assert. A child that never exited is killed and reaped by `Drop` on the
    // way out of this panic, so the failure cannot leak a live daemon.
    let status = status.unwrap_or_else(|| {
        panic!("the daemon did not exit within {EXIT_DEADLINE:?} of one SIGTERM")
    });
    assert!(
        status.success(),
        "graceful shutdown must exit cleanly, got {status}; stderr:\n{}",
        child.stderr(),
    );
    assert!(
        elapsed < SHUTDOWN_BUDGET,
        "shutdown took {elapsed:?}: every usage producer handle must be released \
         before the usage writer is drained, or the drain waits out its abandon deadline",
    );
}

/// Set on a child to hold back the daemon's first poll of its shutdown wait.
/// Read only by a binary built with the crate's `test-utils` feature, which
/// cargo turns on for the binary these tests run.
#[cfg(unix)]
const SHUTDOWN_WAIT_DELAY_ENV: &str = "ROUTECTL_TEST_SHUTDOWN_WAIT_DELAY_MS";

/// How long the shutdown wait is held back: far longer than the parent needs
/// to see `/health` answer and send its signal, so a handler registered only
/// on that first poll is certainly not there yet when the signal lands.
#[cfg(unix)]
const SHUTDOWN_WAIT_DELAY_MS: &str = "3000";

/// The line the daemon logs at info level once its usage writer has drained.
#[cfg(unix)]
const USAGE_DRAINED_LOG_LINE: &str = "usage writer drained";

/// A SIGTERM delivered the moment `/health` first answers must still reach the
/// daemon's handler and run the full graceful shutdown, usage drain included,
/// rather than taking the default action and killing the process.
///
/// The window between the listener answering and the shutdown wait first
/// running is held open with [`SHUTDOWN_WAIT_DELAY_ENV`], so a handler that is
/// registered only when that wait first runs fails here every time instead of
/// by timing luck.
#[cfg(unix)]
#[test]
fn a_sigterm_as_soon_as_health_answers_drains_and_exits_cleanly() {
    use nix::sys::signal::{Signal, kill};
    use nix::unistd::Pid;

    // Arrange: a hermetic daemon logging at info, its shutdown wait held back.
    let port = free_port();
    let (home, config_path) = hermetic_home(port);
    let mut command = serve_command(home.path(), &config_path);
    command
        .env("ROUTECTL_LOG", "info")
        .env("NO_COLOR", "1")
        .env(SHUTDOWN_WAIT_DELAY_ENV, SHUTDOWN_WAIT_DELAY_MS);
    let child = command
        .spawn()
        .unwrap_or_else(|e| panic!("spawn {BIN} serve on port {port}: {e}"));
    let mut child = ServeChild { child: Some(child) };
    let lines = child.stderr_lines();
    await_serving(&mut child, port);

    // Act: one SIGTERM to the CHILD the moment it first serves.
    kill(Pid::from_raw(child.id() as i32), Signal::SIGTERM).expect("SIGTERM the child");
    let status = child.wait_until(EXIT_DEADLINE);

    // Assert. The reader thread ends once the exited child's stderr closes.
    let status = status.unwrap_or_else(|| {
        panic!("the daemon did not exit within {EXIT_DEADLINE:?} of one SIGTERM")
    });
    let stderr: Vec<String> = lines.iter().collect();
    assert!(
        status.success(),
        "a SIGTERM right after startup must exit cleanly, got {status}; stderr:\n{}",
        stderr.join("\n"),
    );
    assert!(
        stderr
            .iter()
            .any(|line| line.contains(USAGE_DRAINED_LOG_LINE)),
        "a SIGTERM right after startup must drain the usage writer; stderr:\n{}",
        stderr.join("\n"),
    );
}

/// A real daemon must receive SIGHUP through its installed handler and log
/// the reload trigger, rather than taking the default disposition and dying.
///
/// The fan-out from a trigger to reload requests is pinned in-process by the
/// reload unit tests; this pins the remaining piece only a real signal can:
/// the handler is installed by the time the daemon serves, and a delivery
/// reaches the fan-out loop in the shipped binary.
#[cfg(unix)]
#[test]
fn a_serving_daemon_logs_the_reload_trigger_on_sighup() {
    use nix::sys::signal::{Signal, kill};
    use nix::unistd::Pid;

    // Arrange: a hermetic daemon logging at info, serving.
    let port = free_port();
    let (home, config_path) = hermetic_home(port);
    let mut command = serve_command(home.path(), &config_path);
    command.env("ROUTECTL_LOG", "info").env("NO_COLOR", "1");
    let child = command
        .spawn()
        .unwrap_or_else(|e| panic!("spawn {BIN} serve on port {port}: {e}"));
    let mut child = ServeChild { child: Some(child) };
    let lines = child.stderr_lines();
    await_serving(&mut child, port);

    // Act: exactly one SIGHUP, to the CHILD's pid.
    kill(Pid::from_raw(child.id() as i32), Signal::SIGHUP).expect("SIGHUP the child");

    // Assert. Every exit path drops `child`, which kills and reaps it.
    let until = Instant::now() + SIGHUP_LOG_DEADLINE;
    let mut seen = Vec::new();
    while let Some(left) = until.checked_duration_since(Instant::now()) {
        match lines.recv_timeout(left) {
            Ok(line) if line.contains(SIGHUP_LOG_LINE) => return,
            Ok(line) => seen.push(line),
            Err(_) => break,
        }
    }
    let status = child.wait_until(Duration::ZERO);
    panic!(
        "the daemon did not log {SIGHUP_LOG_LINE:?} within {SIGHUP_LOG_DEADLINE:?} of one \
         SIGHUP (exit status: {status:?}); stderr:\n{}",
        seen.join("\n"),
    );
}

/// The shipped example config, verbatim.
#[cfg(unix)]
const EXAMPLE_CONFIG: &str = include_str!("../../../examples/config.toml");

/// The example's Bedrock provider, which uses the AWS default credential chain.
#[cfg(unix)]
const EXAMPLE_BEDROCK_PROVIDER: &str = "bedrock";

/// The example's catch-all alias that routes to a Bedrock-backed model.
#[cfg(unix)]
const EXAMPLE_BEDROCK_ALIAS: &str = "claude-sonnet-*";

/// The example config with every `oauth://` provider removed, plus everything
/// that only reaches the daemon through one: pools with such a member, models
/// routed at those pools or providers, and alias targets naming those models.
///
/// Why not verbatim: an `oauth://` ref resolves against a stored login, and a
/// hermetic home has none, so router build refuses every pool whose members
/// are all unreadable when an alias routes at it. Nothing else changes -- the
/// Bedrock default-chain provider and the aliases reaching it stay exactly as
/// shipped, which is the startup path under test. Derived from the shipped
/// file rather than copied so a change to the example reaches this test.
#[cfg(unix)]
fn example_config_without_oauth(port: u16) -> String {
    let mut doc: toml_edit::DocumentMut = EXAMPLE_CONFIG.parse().expect("example config parses");
    doc["server"]["port"] = toml_edit::value(i64::from(port));

    let providers = doc["providers"].as_table_mut().expect("[providers]");
    let oauth_providers = keys_where(providers, |entry| {
        entry
            .get("credential")
            .and_then(toml_edit::Item::as_str)
            .is_some_and(|r| r.starts_with("oauth://"))
    });
    providers.retain(|name, _| !oauth_providers.contains(&name.to_string()));

    let pools = doc["pools"].as_table_mut().expect("[pools]");
    let dead_pools = keys_where(pools, |entry| {
        entry["members"]
            .as_array()
            .expect("pool members")
            .iter()
            .any(|m| {
                oauth_providers
                    .iter()
                    .any(|p| Some(p.as_str()) == m.as_str())
            })
    });
    pools.retain(|name, _| !dead_pools.contains(&name.to_string()));

    let models = doc["models"].as_table_mut().expect("[models]");
    let dead_models = keys_where(models, |entry| {
        let provider = entry["provider"].as_str().expect("model provider");
        oauth_providers
            .iter()
            .chain(&dead_pools)
            .any(|d| d == provider)
    });
    models.retain(|name, _| !dead_models.contains(&name.to_string()));

    let is_dead = |v: &toml_edit::Value| dead_models.iter().any(|m| Some(m.as_str()) == v.as_str());
    let aliases = doc["aliases"].as_table_mut().expect("[aliases]");
    aliases.retain(|_, target| match target.as_value_mut() {
        Some(toml_edit::Value::Array(chain)) => {
            chain.retain(|v| !is_dead(v));
            !chain.is_empty()
        }
        Some(single) => !is_dead(single),
        None => true,
    });

    doc.to_string()
}

/// Names of the entries in `table` whose body satisfies `pred`.
#[cfg(unix)]
fn keys_where(table: &toml_edit::Table, pred: impl Fn(&toml_edit::Item) -> bool) -> Vec<String> {
    table
        .iter()
        .filter(|(_, entry)| pred(entry))
        .map(|(name, _)| name.to_string())
        .collect()
}

/// Every `env://VAR` name the config text references.
#[cfg(unix)]
fn env_ref_names(config: &str) -> Vec<String> {
    let mut names: Vec<String> = config
        .split("\"env://")
        .skip(1)
        .filter_map(|rest| rest.split('"').next())
        .map(str::to_string)
        .collect();
    names.sort();
    names.dedup();
    names
}

/// A child `routectl serve` with a CLEARED environment: nothing ambient --
/// no AWS profile, proxy, token file, or IMDS endpoint -- can satisfy or
/// redirect startup. Every `env://` ref gets a synthetic value and the AWS
/// default chain is satisfied by synthetic environment credentials, so router
/// build completes without any provider request.
#[cfg(unix)]
fn hermetic_serve_command(home: &Path, config: &Path, env_refs: &[String]) -> Command {
    let mut command = Command::new(BIN);
    command
        .env_clear()
        .arg("--config")
        .arg(config)
        .arg("serve")
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("ROUTECTL_LOG", "error")
        .env("AWS_EC2_METADATA_DISABLED", "true")
        .env("AWS_ACCESS_KEY_ID", "AKIDSYNTHETICSMOKE")
        .env("AWS_SECRET_ACCESS_KEY", "synthetic-smoke-secret")
        .env("AWS_CONFIG_FILE", home.join(".aws").join("config"))
        .env(
            "AWS_SHARED_CREDENTIALS_FILE",
            home.join(".aws").join("credentials"),
        )
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    for name in env_refs {
        command.env(name, format!("synthetic-{name}"));
    }
    command
}

/// The shipped example config -- with its Bedrock provider building the AWS
/// default credential chain at router build -- must boot to a serving daemon
/// and shut down cleanly on SIGTERM, under an environment that carries nothing
/// but synthetic values.
#[cfg(unix)]
#[test]
fn the_example_config_boots_and_shuts_down_cleanly_in_a_cleared_environment() {
    use nix::sys::signal::{Signal, kill};
    use nix::unistd::Pid;

    // Arrange
    let port = free_port();
    let home = tempfile::tempdir().expect("tempdir");
    let config_dir = home.path().join(".config").join("routectl");
    std::fs::create_dir_all(&config_dir).expect("mkdir config dir");
    let config_path = config_dir.join("config.toml");
    let config = example_config_without_oauth(port);
    assert!(
        config.contains(&format!("[providers.{EXAMPLE_BEDROCK_PROVIDER}]"))
            && config.contains(r#"credential = "aws://chain""#)
            && config.contains(&format!("\"{EXAMPLE_BEDROCK_ALIAS}\"")),
        "the derived config must keep the Bedrock default-chain provider and its alias:\n{config}",
    );
    std::fs::write(&config_path, &config).expect("write config");
    let env_refs = env_ref_names(&config);
    let child = hermetic_serve_command(home.path(), &config_path, &env_refs)
        .spawn()
        .unwrap_or_else(|e| panic!("spawn {BIN} serve on port {port}: {e}"));
    let mut child = ServeChild { child: Some(child) };
    await_serving(&mut child, port);

    // Act
    kill(Pid::from_raw(child.id() as i32), Signal::SIGTERM).expect("SIGTERM the child");
    let status = child.wait_until(EXIT_DEADLINE);

    // Assert
    let status = status.unwrap_or_else(|| {
        panic!("the daemon did not exit within {EXIT_DEADLINE:?} of one SIGTERM")
    });
    let stderr = child.stderr();
    assert!(
        status.success(),
        "SIGTERM must exit cleanly, got {status}; stderr:\n{stderr}"
    );
    assert!(
        !stderr.contains("panicked"),
        "the daemon must not panic; stderr:\n{stderr}"
    );
}

/// Append `d0 -> d1 -> ... -> d{edges} -> model` to the config at `path`,
/// with the provider and model it ends at.
#[cfg(unix)]
fn append_nested_aliases(path: &Path, edges: usize) {
    let key_ref = routectl_testkit::secret_file_ref("test-key");
    let mut text = std::fs::read_to_string(path).expect("read config");
    text.push_str(&format!(
        "[providers.p]\nformat = \"openai-chat\"\nbase_url = \"http://127.0.0.1:1\"\n\
         credential = \"{key_ref}\"\nauth = \"bearer\"\n\
         [models.m]\nprovider = \"p\"\nupstream = \"u\"\n[aliases]\n"
    ));
    for i in 0..edges {
        text.push_str(&format!("d{i} = \"d{}\"\n", i + 1));
    }
    text.push_str(&format!("d{edges} = \"m\"\n"));
    std::fs::write(path, text).expect("write config");
}

/// The daemon starts on eight nested alias edges and refuses to start on
/// nine, naming the alias and the limit.
#[cfg(unix)]
#[test]
fn startup_refuses_nine_nested_alias_edges_and_serves_eight() {
    // Arrange
    let accepted_port = free_port();
    let (accepted_home, accepted_config) = hermetic_home(accepted_port);
    append_nested_aliases(&accepted_config, 8);
    let refused_port = free_port();
    let (refused_home, refused_config) = hermetic_home(refused_port);
    append_nested_aliases(&refused_config, 9);

    // Act
    let mut accepted = ServeChild::spawn(accepted_home.path(), &accepted_config, accepted_port);
    await_serving(&mut accepted, accepted_port);
    let mut refused = ServeChild::spawn(refused_home.path(), &refused_config, refused_port);
    let status = refused.wait_until(EXIT_DEADLINE);

    // Assert
    let status = status.expect("a refused config must end the process");
    let stderr = refused.stderr();
    assert!(!status.success(), "{status}; stderr:\n{stderr}");
    assert!(
        stderr.contains("alias `d0`: nested 9 aliases deep, over the limit of 8: d0 -> d1"),
        "stderr:\n{stderr}"
    );
}
