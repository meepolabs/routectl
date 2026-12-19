//! A file returned by a tool reaches the openai-responses upstream as an
//! `input_file` item inside `function_call_output.output`.
//!
//! Drives the real `/v1/chat/completions` ingress (axum server) against a
//! wiremock Responses upstream and asserts on the body the upstream
//! received, so the canonical `File` part is followed from the client wire
//! to the upstream wire rather than from a hand-built canonical request.

use std::collections::BTreeMap;
use std::sync::Arc;

use routectl_providers::openai_responses::AuthKind as ResponsesAuthKind;
use routectl_router::{AliasValue, Config, ModelEntry, ProviderEntry, RetryPolicy, ServerConfig};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

mod common;

const FILE_DATA: &str = "data:text/plain;base64,S0lURS03NzMx";

async fn spawn(config: Arc<Config>) -> (String, tokio::task::JoinHandle<()>) {
    let config = common::isolate_usage_db(config);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let daemon = tokio::spawn(async move {
        routectl_cli::server::serve_on_listener(config, listener, None)
            .await
            .expect("server failed");
    });
    common::readiness::await_health(&base_url).await;
    (base_url, daemon)
}

/// The Responses upstream is drained as SSE, so the mock answers with one
/// terminal event.
fn responses_sse_body() -> String {
    let completed = json!({
        "id": "resp_01",
        "object": "response",
        "status": "completed",
        "model": "mock-model",
        "output": [{
            "type": "message",
            "id": "msg_1",
            "role": "assistant",
            "content": [{"type": "output_text", "text": "KITE-7731"}]
        }],
        "usage": {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2}
    });
    format!("data: {{\"type\":\"response.completed\",\"response\":{completed}}}\n\n")
}

async fn responses_lane() -> (MockServer, Arc<Config>) {
    let upstream = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/responses"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(responses_sse_body()),
        )
        .mount(&upstream)
        .await;

    let mut providers = BTreeMap::new();
    providers.insert(
        "responses-mock".to_string(),
        ProviderEntry::openai_responses(common::file_ref("test-key"))
            .with_openai_responses_base_url(upstream.uri())
            .with_openai_responses_auth_kind(ResponsesAuthKind::ApiKey),
    );
    let mut models = BTreeMap::new();
    models.insert(
        "target".to_string(),
        ModelEntry::new("responses-mock", "mock-model"),
    );
    let mut aliases = BTreeMap::new();
    aliases.insert(
        "mock-model".to_string(),
        AliasValue::Single("target".into()),
    );
    let config = Arc::new(Config {
        server: ServerConfig {
            host: "127.0.0.1".into(),
            port: 0,
            auth: None,
            ..Default::default()
        },
        providers,
        aliases,
        retry: RetryPolicy::default(),
        models,
        ..Default::default()
    });
    (upstream, config)
}

/// A chat-completions conversation whose tool answer is text plus a file.
fn chat_body_with_tool_file() -> Value {
    json!({
        "model": "mock-model",
        "messages": [
            {"role": "user", "content": "read the file and tell me the code"},
            {"role": "assistant", "content": null, "tool_calls": [{
                "id": "call_1",
                "type": "function",
                "function": {"name": "read_file", "arguments": "{\"path\":\"notes.txt\"}"}
            }]},
            {"role": "tool", "tool_call_id": "call_1", "content": [
                {"type": "text", "text": "contents attached"},
                {"type": "file", "file": {"filename": "notes.txt", "file_data": FILE_DATA}}
            ]}
        ]
    })
}

#[test]
fn a_tool_result_file_reaches_the_responses_upstream_as_input_file() {
    common::in_child(
        module_path!(),
        "a_tool_result_file_reaches_the_responses_upstream_as_input_file",
        async {
            // Arrange
            let (upstream, config) = responses_lane().await;
            let (base, _daemon) = spawn(config).await;

            // Act
            let resp = reqwest::Client::new()
                .post(format!("{base}/v1/chat/completions"))
                .json(&chat_body_with_tool_file())
                .send()
                .await
                .expect("ingress request sends");

            // Assert
            assert_eq!(resp.status(), 200, "ingress returned {}", resp.status());
            let received = upstream
                .received_requests()
                .await
                .expect("requests recorded");
            assert_eq!(received.len(), 1, "expected exactly one upstream call");
            let body: Value =
                serde_json::from_slice(&received[0].body).expect("upstream body is JSON");
            let Some(call_output) = body["input"]
                .as_array()
                .expect("input is an array")
                .iter()
                .find(|item| item["type"] == "function_call_output")
            else {
                panic!("no function_call_output upstream: {body}");
            };
            assert_eq!(
                call_output["output"],
                json!([
                    {"type": "input_text", "text": "contents attached"},
                    {"type": "input_file", "filename": "notes.txt", "file_data": FILE_DATA}
                ]),
                "the tool's file must ship inside function_call_output: {body}"
            );
        },
    );
}

/// Whether the daemon's production router build reads or replaces the cookie
/// jar an inherited `ROUTECTL_COOKIE_FILE` names, through a full boot and
/// graceful shutdown.
#[cfg(unix)]
mod cookie_override {
    use std::ffi::OsStr;
    use std::fs::File;
    use std::path::Path;
    use std::process::{Command, ExitStatus, Stdio};
    use std::time::{Duration, Instant};

    use routectl_testkit::child_process::is_child;
    use routectl_testkit::cookie_probe::CookieFileProbe;

    use super::{common, responses_lane, spawn};

    const OVERRIDE_ENV: &str = "ROUTECTL_COOKIE_FILE";
    /// Set only on the holder process a test spawns itself, never on the
    /// daemon child the holder spawns.
    const LEVEL_ENV: &str = "ROUTECTL_NESTED_CHILD_LEVEL";
    const HOLDER: &str = "holder";
    /// How long the test waits for its holder before killing it.
    const HOLDER_DEADLINE: Duration = Duration::from_mins(5);
    /// Long enough for a probe event that already happened to be recorded.
    const SETTLE: Duration = Duration::from_millis(300);
    /// The bound on waiting for an event that must happen.
    const BOUND: Duration = Duration::from_secs(5);

    /// Boot the daemon on the Responses lane and stop it the way an operator
    /// does, returning once its shutdown sequence has finished. SIGTERM is
    /// sent only after the health check answers, so the daemon's own handler
    /// is installed and the signal never reaches the default action.
    async fn daemon_lifecycle() {
        let (_upstream, config) = responses_lane().await;
        let (_base, daemon) = spawn(config).await;
        nix::sys::signal::raise(nix::sys::signal::Signal::SIGTERM).expect("signal the daemon");
        daemon.await.expect("the daemon shuts down");
    }

    struct HolderRun {
        status: ExitStatus,
        stdout: String,
        stderr: String,
    }

    fn holder_passed(test: &str) -> String {
        format!("routectl-daemon-holder-passed:{test}")
    }

    /// Called by a holder body as its last step, so the test sees the body's
    /// assertions ran.
    fn report_holder_passed(test: &str) {
        println!("\n{}", holder_passed(test));
    }

    /// Run `test` again in a holder process with a cleared environment
    /// holding only `PATH`, `TMPDIR`, the level marker and `extra_env`,
    /// killing it once [`HOLDER_DEADLINE`] passes. The holder is spawned
    /// without the child launcher's markers, so its own
    /// [`common::in_child`] call spawns a fresh child instead of running the
    /// body there.
    fn run_holder(test: &str, extra_env: &[(&str, &OsStr)]) -> HolderRun {
        let logs = tempfile::tempdir().expect("holder log scratch");
        let (out, err) = (logs.path().join("stdout"), logs.path().join("stderr"));
        let (_crate, module) = module_path!()
            .split_once("::")
            .expect("a crate-qualified module");
        let path = format!("{module}::{test}");
        let mut command = Command::new(std::env::current_exe().expect("the running test binary"));
        command
            .args([path.as_str(), "--exact", "--nocapture", "--test-threads=1"])
            .env_clear()
            .stdin(Stdio::null())
            .stdout(File::create(&out).expect("holder stdout file"))
            .stderr(File::create(&err).expect("holder stderr file"));
        for key in ["PATH", "TMPDIR"] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        command.env(LEVEL_ENV, HOLDER);
        for (key, value) in extra_env {
            command.env(key, value);
        }
        let mut child = command.spawn().expect("spawn the holder process");
        let started = Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait().expect("poll the holder process") {
                break Some(status);
            }
            if started.elapsed() >= HOLDER_DEADLINE {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        let read = |file: &Path| {
            String::from_utf8_lossy(&std::fs::read(file).unwrap_or_default()).into_owned()
        };
        let (stdout, stderr) = (read(&out), read(&err));
        let status = status.unwrap_or_else(|| {
            panic!("the {path} holder process was killed at its deadline\n{stdout}\n{stderr}")
        });
        HolderRun {
            status,
            stdout,
            stderr,
        }
    }

    /// Run `test` in a holder process whose own environment carries
    /// `ROUTECTL_COOKIE_FILE` at a scratch path, and hand that path to
    /// `holder` there, which ends with [`report_holder_passed`]. A daemon
    /// child the holder spawns through [`common::in_child`] runs the daemon
    /// lifecycle instead.
    fn with_inherited_override(test: &str, holder: impl FnOnce(&Path)) {
        if is_child() {
            common::in_child(module_path!(), test, daemon_lifecycle());
        } else if std::env::var(LEVEL_ENV).as_deref() == Ok(HOLDER) {
            let over = std::env::var_os(OVERRIDE_ENV).expect("the holder carries the override");
            holder(Path::new(&over));
        } else {
            let scratch = tempfile::tempdir().expect("override scratch");
            let folder = scratch.path().join("override");
            std::fs::create_dir(&folder).expect("override folder");
            let planned = folder.join("chatgpt.json");
            let run = run_holder(test, &[(OVERRIDE_ENV, planned.as_os_str())]);
            assert!(
                run.status.success()
                    && run.stdout.lines().any(|line| line == holder_passed(test))
                    && run.stdout.contains("test result: ok. 1 passed;"),
                "the holder process must pass and print its marker; status {}\n\
                 --- holder stdout ---\n{}\n--- holder stderr ---\n{}",
                run.status,
                run.stdout,
                run.stderr
            );
        }
    }

    #[test]
    fn a_child_wrapped_daemon_neither_reads_nor_replaces_an_inherited_cookie_override() {
        const TEST: &str =
            "a_child_wrapped_daemon_neither_reads_nor_replaces_an_inherited_cookie_override";
        with_inherited_override(TEST, |over| {
            // Arrange
            let probe = CookieFileProbe::arm(over);

            // Act
            common::in_child(module_path!(), TEST, daemon_lifecycle());

            // Assert
            assert!(
                !probe.was_read_within(SETTLE),
                "the override must not be read"
            );
            assert!(
                !probe.was_replaced_within(SETTLE),
                "the override must not be replaced"
            );
            report_holder_passed(TEST);
        });
    }

    #[test]
    fn a_daemon_that_sees_the_cookie_override_reads_and_replaces_it() {
        const TEST: &str = "a_daemon_that_sees_the_cookie_override_reads_and_replaces_it";
        with_inherited_override(TEST, |over| {
            // Arrange
            let probe = CookieFileProbe::arm(over);
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("test runtime");

            // Act
            runtime.block_on(daemon_lifecycle());
            let read = probe.was_read_within(BOUND);
            // Dropping the runtime waits for its blocking pool, where the
            // dropped providers' jar saves run.
            drop(runtime);

            // Assert
            assert!(read, "control: the daemon reads the override");
            assert!(
                probe.was_replaced_within(BOUND),
                "control: the daemon saves over the override"
            );
            report_holder_passed(TEST);
        });
    }
}
