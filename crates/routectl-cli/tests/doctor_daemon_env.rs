//! `routectl doctor` against a running daemon whose environment differs from
//! its own: the needs-attention block is the daemon's state, while doctor's
//! credential checks read the shell doctor runs in.
//!
//! Real binary, two processes, since the two environments are the subject.
//! The one provider address is a closed loopback port.

use std::path::Path;
use std::process::{Child, Command, Stdio};

use routectl_router::CURRENT_CONFIG_VERSION as CURRENT;

#[path = "common/bounded_child.rs"]
mod bounded_child;
#[path = "common/readiness.rs"]
mod readiness;

const BIN: &str = env!("CARGO_BIN_EXE_routectl");
const KEY_VAR: &str = "ROUTECTL_DOCTOR_DAEMON_ENV_TEST_KEY";

/// A daemon killed and reaped when the test ends, a failed one included.
struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// `routectl --config <config>` under the scratch `home`, without the key
/// variable.
fn routectl(home: &Path, config: &Path) -> Command {
    let mut command = Command::new(BIN);
    command
        .arg("--config")
        .arg(config)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("NO_COLOR", "1")
        .env("RUST_LOG", "error")
        .env_remove("ROUTECTL_CONFIG")
        .env_remove(KEY_VAR)
        .stdin(Stdio::null());
    command
}

fn doctor(home: &Path, config: &Path, key: Option<&str>) -> String {
    let mut command = routectl(home, config);
    command.arg("doctor");
    if let Some(key) = key {
        command.env(KEY_VAR, key);
    }
    let output = bounded_child::run_to_exit(&mut command);
    String::from_utf8(output.stdout).expect("doctor prints UTF-8")
}

#[tokio::test]
async fn doctor_lists_a_model_the_daemon_could_not_load_though_its_own_shell_has_the_variable() {
    // Arrange
    let home = tempfile::tempdir().expect("tempdir");
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|listener| listener.local_addr())
        .expect("a loopback port")
        .port();
    let config = home.path().join("config.toml");
    std::fs::write(
        &config,
        format!(
            "version = {CURRENT}\n[server]\nhost = \"127.0.0.1\"\nport = {port}\n\
             [usage]\ndb_path = \"{}\"\n\
             [providers.keyed]\nformat = \"openai-chat\"\nbase_url = \"http://127.0.0.1:1\"\n\
             auth = \"bearer\"\ncredential = \"env://{KEY_VAR}\"\n\
             [models.m-keyed]\nprovider = \"keyed\"\nupstream = \"m\"\n",
            home.path().join("usage.db").display()
        ),
    )
    .expect("write config");
    let _daemon = Daemon(
        routectl(home.path(), &config)
            .arg("serve")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn the daemon"),
    );
    readiness::await_health(&format!("http://127.0.0.1:{port}")).await;

    // Act
    let without = doctor(home.path(), &config, None);
    let with = doctor(home.path(), &config, Some("synthetic-key"));

    // Assert
    let item =
        format!("  degraded model_not_loaded: m-keyed: Failed to load: env var {KEY_VAR} not set");
    let fix = "      remediation: set the variable where routectl runs, then restart routectl";
    for (shell, stdout) in [("without", &without), ("with", &with)] {
        let lines: Vec<&str> = stdout.lines().collect();
        assert!(lines.contains(&item.as_str()), "{shell}: {stdout}");
        assert!(lines.contains(&fix), "{shell}: {stdout}");
    }
    let unresolved = "keyed: env:// reference does not resolve";
    assert!(without.contains(unresolved), "control: {without}");
    assert!(!with.contains(unresolved), "{with}");
    assert!(
        with.contains("keyed: env:// reference resolves"),
        "doctor's own check reads its shell: {with}"
    );
    assert!(!with.contains("synthetic-key"), "{with}");
}
