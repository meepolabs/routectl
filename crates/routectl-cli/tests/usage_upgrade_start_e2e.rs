//! Real `routectl serve` starts on a ledger one schema version behind whose
//! last step fails, then succeeds.
//!
//! Driven against the real binary in a child process because the property is
//! one of a whole start: every part of it that needs the ledger shares one
//! attempt to open and upgrade it.
//!
//! Isolation: the child runs with a cleared environment whose `HOME` and
//! `XDG_CONFIG_HOME` point into a fresh tempdir, and calls no upstream.

#![cfg(unix)]

mod common;

use std::path::Path;
use std::process::{Child, Command, Stdio};

use routectl_router::CURRENT_CONFIG_VERSION;
use routectl_usage::SCHEMA_VERSION;

const FAILED: &str = "usage db open failed -- running degraded";

/// A child daemon, killed and reaped when dropped.
struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Start a daemon in `home`, wait until it serves, stop it, return its log.
async fn start_and_stop(home: &Path) -> String {
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .expect("free port")
        .port();
    let dir = home.join(".config").join("routectl");
    let config = dir.join("config.toml");
    std::fs::write(
        &config,
        format!(
            "version = {CURRENT_CONFIG_VERSION}\n\
             [server]\nhost = \"127.0.0.1\"\nport = {port}\n\
             [providers.local]\nformat = \"anthropic-messages\"\n\
             base_url = \"http://127.0.0.1:9\"\n\
             credential = \"env://LOCAL_KEY\"\nauth = \"x-api-key\"\n\
             [models.served]\nprovider = \"local\"\nupstream = \"up-model\"\n\
             [aliases]\ndefault = \"served\"\n"
        ),
    )
    .expect("config");
    let log = home.join("daemon.log");
    let child = Command::new(env!("CARGO_BIN_EXE_routectl"))
        .env_clear()
        .arg("--config")
        .arg(config)
        .arg("serve")
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("LOCAL_KEY", "k")
        .env("ROUTECTL_LOG", "info")
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(&log).expect("log file"))
        .spawn()
        .expect("spawn");
    let mut daemon = Daemon(child);
    common::readiness::await_health(&format!("http://127.0.0.1:{port}")).await;
    let pid = i32::try_from(daemon.0.id()).expect("pid");
    nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(pid),
        nix::sys::signal::Signal::SIGTERM,
    )
    .expect("SIGTERM");
    assert!(daemon.0.wait().expect("exit").success());
    std::fs::read_to_string(log).expect("log")
}

fn copies(dir: &Path) -> usize {
    std::fs::read_dir(dir)
        .expect("read dir")
        .filter(|e| {
            let name = e.as_ref().expect("entry").file_name();
            Path::new(&name).extension().is_some_and(|e| e == "bak")
        })
        .count()
}

#[tokio::test]
async fn each_start_tries_a_failing_upgrade_once_and_still_serves() {
    // Arrange: every attempt completes one copy before its step fails, so the
    // copies count the attempts.
    let home = tempfile::tempdir().expect("tempdir");
    let dir = home.path().join(".config").join("routectl");
    std::fs::create_dir_all(&dir).expect("config dir");
    let ledger = dir.join("usage.db");
    drop(routectl_usage::open(&ledger).expect("seed"));
    let raw = rusqlite::Connection::open(&ledger).expect("raw");
    raw.execute_batch(&format!(
        "PRAGMA user_version = {};
         CREATE TRIGGER refuse_step BEFORE INSERT ON meta WHEN NEW.value = '{SCHEMA_VERSION}'
         BEGIN SELECT RAISE(ABORT, 'step refused'); END;",
        SCHEMA_VERSION - 1
    ))
    .expect("lower");
    drop(raw);

    for start in 1..=2 {
        // Act
        let log = start_and_stop(home.path()).await;

        // Assert
        assert_eq!(copies(&dir), start, "{log}");
        assert_eq!(log.matches(FAILED).count(), 1, "{log}");
        for phrase in ["step refused", "usage is not being recorded"] {
            assert!(log.contains(phrase), "{phrase:?} in:\n{log}");
        }
    }

    rusqlite::Connection::open(&ledger)
        .expect("raw")
        .execute_batch("DROP TRIGGER refuse_step")
        .expect("allow");
    let log = start_and_stop(home.path()).await;
    assert!(!log.contains(" ERROR "), "{log}");
    assert_eq!(copies(&dir), 2, "{log}");
    assert!(routectl_usage::open_readonly(&ledger).is_ok());
}
