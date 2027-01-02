//! A real `routectl serve` started on a ledger that still holds the
//! `would_trim_*` values earlier releases recorded, and started again once they
//! are gone, each with and without a capability boundary to restate.
//!
//! Driven against the real binary in a child process because the usage writer
//! does the clear on its own thread, between the writes and the boundary commit
//! the booting daemon asks it for.
//!
//! Isolation: the child runs with a cleared environment whose `HOME` and
//! `XDG_CONFIG_HOME` point into a fresh tempdir, against a loopback upstream.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use routectl_router::{CURRENT_CONFIG_VERSION, FROZEN_CATALOG_VERSION, FROZEN_OVERLAY_REVISION};
use routectl_usage::{CapabilityEvent, insert_capability_event};
use serde_json::{Value, json};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

const BIN: &str = env!("CARGO_BIN_EXE_routectl");
const DEADLINE: Duration = Duration::from_secs(30);
const SEEDED: i64 = 40;
const SENT: usize = 5;

fn now_ms() -> i64 {
    let since = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("after epoch");
    i64::try_from(since.as_millis()).expect("fits")
}

/// A ledger whose rows are calibration evidence for one lane and also hold
/// trim values, after a tombstone of this build's revision or an older one.
fn seed(ledger: &Path, restate: bool) {
    let db = routectl_usage::open(ledger).expect("open");
    let catalog = i64::from(FROZEN_CATALOG_VERSION) - i64::from(restate);
    let overlay = i64::try_from(FROZEN_OVERLAY_REVISION).expect("fits");
    insert_capability_event(
        db.conn(),
        &CapabilityEvent::tombstone(now_ms(), catalog, overlay),
    )
    .expect("tombstone");
    for i in 0..SEEDED {
        db.conn()
            .execute(
                "INSERT INTO requests (ts_start, ts_end, request_id, ingress_dialect, \
                 requested_model, alias, stream, outcome, latency_ms, tool_count, msg_count, \
                 attempt_count, fallback_count, provider_kind, upstream, session_id, \
                 calib_estimated_tokens, calib_prompt_tokens, would_trim_tokens) \
                 VALUES (?1, ?1, ?2, 'anthropic', 'm', 'm', 0, 'ok', 1, 0, 1, 1, 0, \
                 'anthropic-api', 'up-model', ?3, 1000, 1200, ?4)",
                rusqlite::params![
                    now_ms() - 60_000,
                    format!("seed-{i}"),
                    format!("session-{}", i % 5),
                    i
                ],
            )
            .expect("row");
    }
}

fn write_config(home: &Path, port: u16, upstream: &str) -> PathBuf {
    let dir = home.join(".config").join("routectl");
    std::fs::create_dir_all(&dir).expect("config dir");
    let path = dir.join("config.toml");
    std::fs::write(
        &path,
        format!(
            "version = {CURRENT_CONFIG_VERSION}\n\
             [server]\nhost = \"127.0.0.1\"\nport = {port}\n\
             [providers.local]\nformat = \"anthropic-messages\"\nbase_url = \"{upstream}\"\n\
             credential = \"env://LOCAL_KEY\"\nauth = \"x-api-key\"\n\
             [models.served]\nprovider = \"local\"\nupstream = \"up-model\"\n\
             [aliases]\ndefault = \"served\"\n"
        ),
    )
    .expect("config");
    path
}

/// A child daemon, killed and reaped when dropped.
struct Daemon {
    child: Child,
    base: String,
    log: PathBuf,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Daemon {
    fn start(home: &Path, upstream: &str, name: &str) -> Self {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|l| l.local_addr())
            .expect("free port")
            .port();
        let config = write_config(home, port, upstream);
        let log = home.join(format!("{name}.log"));
        let child = Command::new(BIN)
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
        Self {
            child,
            base: format!("http://127.0.0.1:{port}"),
            log,
        }
    }

    fn log(&self) -> String {
        std::fs::read_to_string(&self.log).expect("log")
    }

    async fn get(&self, path: &str) -> Value {
        let response = reqwest::get(format!("{}{path}", self.base))
            .await
            .expect("response");
        assert!(response.status().is_success(), "{path}: {response:?}");
        response.json().await.expect("json")
    }

    async fn until_healthy(&self) {
        let limit = Instant::now() + DEADLINE;
        while !matches!(reqwest::get(format!("{}/health", self.base)).await,
            Ok(r) if r.status().is_success())
        {
            assert!(Instant::now() < limit, "never served:\n{}", self.log());
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    async fn send(&self, request_id: &str) {
        let body = json!({"model": "m", "max_tokens": 16,
            "messages": [{"role": "user", "content": "hi"}]});
        let response = reqwest::Client::new()
            .post(format!("{}/v1/messages", self.base))
            .header("x-request-id", request_id)
            .json(&body)
            .send()
            .await
            .expect("response");
        assert!(response.status().is_success(), "{response:?}");
    }

    fn stop(mut self) {
        use nix::sys::signal::{Signal, kill};
        let pid = i32::try_from(self.child.id()).expect("pid");
        kill(nix::unistd::Pid::from_raw(pid), Signal::SIGTERM).expect("SIGTERM");
        assert!(self.child.wait().expect("exit").success(), "{}", self.log());
        assert!(self.log().contains("usage writer drained"));
    }
}

fn read(ledger: &Path, sql: &str) -> i64 {
    let db = routectl_usage::open_readonly(ledger).expect("read");
    db.conn().query_row(sql, [], |r| r.get(0)).expect(sql)
}

async fn until_recorded(ledger: &Path, name: &str) {
    let sql = format!("SELECT COUNT(*) FROM requests WHERE request_id LIKE '{name}-%'");
    let limit = Instant::now() + routectl_usage::test_support::WRITER_HANG_LIMIT;
    while read(ledger, &sql) < SENT as i64 {
        assert!(Instant::now() < limit, "{name}: rows never recorded");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn upstream() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "msg_1", "type": "message", "role": "assistant", "model": "up-model",
            "content": [{"type": "text", "text": "done"}], "stop_reason": "end_turn",
            "stop_sequence": null, "usage": {"input_tokens": 9, "output_tokens": 1}
        })))
        .mount(&server)
        .await;
    server
}

#[tokio::test]
async fn a_start_that_clears_and_the_next_one_both_serve_and_record() {
    let upstream = upstream().await;
    for restate in [false, true] {
        let home = tempfile::tempdir().expect("tempdir");
        let dir = home.path().join(".config").join("routectl");
        std::fs::create_dir_all(&dir).expect("config dir");
        let ledger = dir.join("usage.db");
        seed(&ledger, restate);

        for (start, clears) in [("first", true), ("second", false)] {
            // Arrange: the second start has a boundary to restate as well.
            let name = format!("{start}-restate-{restate}");
            if restate && !clears {
                let db = routectl_usage::open(&ledger).expect("open");
                let stale = CapabilityEvent::tombstone(now_ms(), 1, 0);
                insert_capability_event(db.conn(), &stale).expect("tombstone");
            }

            // Act
            let daemon = Daemon::start(home.path(), &upstream.uri(), &name);
            daemon.until_healthy().await;
            for i in 0..SENT {
                daemon.send(&format!("{name}-{i}")).await;
            }
            until_recorded(&ledger, &name).await;
            let usage = daemon.get("/status/usage?window=all").await;
            daemon.get("/health").await;
            let limit = Instant::now() + DEADLINE;
            while clears && !daemon.log().contains("speculative measurements cleared") {
                assert!(Instant::now() < limit, "{name}: never cleared");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }

            // Assert
            let log = daemon.log();
            assert_eq!(
                log.contains("speculative measurements cleared"),
                clears,
                "{name}:\n{log}"
            );
            assert_eq!(
                log.contains("with survivor restatements"),
                restate,
                "{name}:\n{log}"
            );
            assert!(log.contains("lanes_calibrated=1"), "{name}:\n{log}");
            assert!(
                !log.contains(" WARN ") && !log.contains(" ERROR "),
                "{name}:\n{log}"
            );
            let observed = &usage["data"]["observation"];
            assert_eq!(observed["complete"], true, "{name}: {usage}");
            assert_eq!(observed["gap_dropped"], 0, "{name}: {usage}");
            daemon.stop();
            assert_eq!(
                read(&ledger, "SELECT COUNT(would_trim_tokens) FROM requests"),
                0
            );
            assert_eq!(
                read(
                    &ledger,
                    "SELECT CAST(value AS INTEGER) FROM meta \
                     WHERE key = 'speculative_measurements_cleared'"
                ),
                SEEDED
            );
        }
    }
}
