//! A credentials file the real binary cannot read: what a client, the running
//! daemon and `routectl doctor` say, and what brings the logins back. The
//! daemon is a child process with its own config folder, so SIGHUP is a real
//! signal. Its upstream is on loopback and every token is synthetic.
//!
//! Off Unix there are no file modes and no SIGHUP, so what needs them is left
//! out there.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use routectl_router::CURRENT_CONFIG_VERSION;
use serde_json::{Value, json};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

const WAIT: Duration = Duration::from_secs(30);
#[cfg(unix)]
/// Several times what the file watch takes to pass a change on.
const WATCH_WOULD_HAVE_FIRED: Duration = Duration::from_secs(2);
/// Found wherever the location of the credentials file leaks.
const FOLDER: &str = "planted-config-folder";

const DAMAGED: &str = "repair credentials.json; if you remove it instead, every stored login is \
                       gone and each needs a new `routectl login`";
const DAMAGED_TEXT: &str = "{\"schema_version\": 1,";
const OTHER_VERSION: &str = "upgrade routectl; if you remove credentials.json instead, every \
                             stored login is gone and each needs a new `routectl login`";
#[cfg(unix)]
const NOT_PERMITTED: &str = "make credentials.json readable for the user routectl runs as and no \
                             one else (mode 0600); if you remove it instead, every stored login \
                             is gone and each needs a new `routectl login`";
#[cfg(unix)]
const NOT_PERMITTED_SINCE_START: &str = "make credentials.json readable for the user routectl runs as and no one else (mode 0600), \
     then restart routectl; if you remove it instead, every stored login is gone and each needs \
     a new `routectl login`";

fn logins() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("after the epoch")
        .as_secs();
    let login = |account: Option<&str>| {
        json!({
            "access_token": "tok-synthetic", "refresh_token": "rtok-synthetic",
            "token_type": "Bearer", "expires_at_unix": now + 7200, "obtained_at_unix": now,
            "scopes": [], "account": {"email": null, "account_id": account}
        })
    };
    json!({"schema_version": 1, "providers": {
        "test-loopback#direct": login(None),
        "test-loopback#pooled": login(None),
        "codex": login(Some("acct-synthetic")),
        "xai": login(None),
        "anthropic": login(None),
    }})
    .to_string()
}

/// [`logins`] without the xAI and the Codex login.
fn logins_with_two_missing() -> String {
    let mut stored: Value = serde_json::from_str(&logins()).expect("JSON");
    let providers = stored["providers"].as_object_mut().expect("logins");
    for missing in ["xai", "codex"] {
        providers.remove(missing).expect("stored");
    }
    stored.to_string()
}

/// Put a file with `text` and `mode` in the place of `path`, in one step.
fn replace(path: &Path, text: &str, mode: u32) {
    let new = path.with_extension("new");
    std::fs::write(&new, text).expect("write the new file");
    set_mode(&new, mode);
    std::fs::rename(&new, path).expect("put it in place");
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("chmod");
}

#[cfg(not(unix))]
const fn set_mode(_path: &Path, _mode: u32) {}

fn write_logins(path: &Path, text: &str) {
    std::fs::write(path, text).expect("write the credentials file");
    set_mode(path, 0o600);
}

struct Gateway {
    child: Child,
    port: u16,
    home: tempfile::TempDir,
    log: Arc<Mutex<Vec<String>>>,
    _upstream: MockServer,
}

impl Drop for Gateway {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn config_folder(home: &Path) -> PathBuf {
    home.join(FOLDER).join("routectl")
}

fn routectl(home: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_routectl"));
    command
        .arg("--config")
        .arg(config_folder(home).join("config.toml"))
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(FOLDER))
        .env_remove("ROUTECTL_CONFIG")
        .env("ROUTECTL_LOG", "info")
        .env("NO_COLOR", "1")
        .stdin(Stdio::null());
    command
}

impl Gateway {
    /// Start over a credentials file that `spoil` has changed.
    async fn start(spoil: impl FnOnce(&Path)) -> Self {
        let upstream = MockServer::start().await;
        let reply = json!({
            "id": "c1", "object": "chat.completion", "created": 1, "model": "x",
            "choices": [{"index": 0, "finish_reason": "stop",
                         "message": {"role": "assistant", "content": "served"}}],
            "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
        });
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(reply))
            .mount(&upstream)
            .await;
        let home = tempfile::tempdir().expect("tempdir");
        let folder = config_folder(home.path());
        std::fs::create_dir_all(&folder).expect("the config folder");
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|listener| listener.local_addr())
            .expect("a free port")
            .port();
        let entry = |label: &str| {
            format!(
                "[providers.{label}]\nformat = \"openai-chat\"\nbase_url = \"{}\"\n\
                 credential = \"oauth://test-loopback#{label}\"\nauth = \"bearer\"\n\n",
                upstream.uri()
            )
        };
        let config = format!(
            "version = {CURRENT_CONFIG_VERSION}\n\
             [server]\nhost = \"127.0.0.1\"\nport = {port}\n\n[usage]\npoll = false\n\n{}{}\
             [providers.codex-one]\nformat = \"openai-responses\"\n\
             base_url = \"https://chatgpt.com/backend-api/codex\"\n\
             credential = \"oauth://codex\"\nauth = \"bearer\"\n\n\
             [providers.xai-one]\nformat = \"openai-chat\"\n\
             base_url = \"https://api.x.ai/v1\"\n\
             credential = \"oauth://xai\"\nauth = \"bearer\"\n\n\
             [providers.claude-one]\nformat = \"anthropic-messages\"\n\
             base_url = \"https://api.anthropic.com\"\n\
             credential = \"oauth://anthropic\"\nauth = \"bearer\"\n\n\
             [pools.team]\nmembers = [\"pooled\"]\n\n\
             [pools.claude]\nmembers = [\"claude-one\"]\n\n\
             [models.m-xai]\nprovider = \"xai-one\"\nupstream = \"x\"\n\n\
             [models.m-claude]\nprovider = \"claude\"\nupstream = \"x\"\n\n\
             [aliases]\nfast = \"m-xai\"\n\n\
             [models.m-direct]\nprovider = \"direct\"\nupstream = \"x\"\n\n\
             [models.m-pooled]\nprovider = \"team\"\nupstream = \"x\"\n\n\
             [models.m-codex]\nprovider = \"codex-one\"\nupstream = \"gpt-5-codex\"\n",
            entry("direct"),
            entry("pooled"),
        );
        std::fs::write(folder.join("config.toml"), config).expect("write the config");
        let credentials = folder.join("credentials.json");
        write_logins(&credentials, &logins());
        spoil(&credentials);

        let mut child = routectl(home.path())
            .arg("serve")
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start the daemon");
        let stderr = child.stderr.take().expect("piped");
        let log = Arc::new(Mutex::new(Vec::new()));
        let lines = Arc::clone(&log);
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                lines.lock().unwrap().push(line);
            }
        });
        let mut gateway = Self {
            child,
            port,
            home,
            log,
            _upstream: upstream,
        };
        let until = Instant::now() + WAIT;
        while gateway.get("/health").await.is_none() {
            let exited = gateway.child.try_wait().expect("poll");
            assert!(exited.is_none(), "{exited:?}: {:#?}", gateway.lines());
            assert!(Instant::now() < until, "never served");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        gateway
    }

    fn credentials(&self) -> PathBuf {
        config_folder(self.home.path()).join("credentials.json")
    }

    fn lines(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }

    async fn get(&self, route: &str) -> Option<String> {
        let reply = reqwest::get(format!("http://127.0.0.1:{}{route}", self.port)).await;
        reply.ok()?.text().await.ok()
    }

    /// The status and the body a client gets for `model`.
    async fn ask(&self, model: &str) -> (u16, String) {
        let reply = reqwest::Client::new()
            .post(format!(
                "http://127.0.0.1:{}/v1/chat/completions",
                self.port
            ))
            .json(&json!({"model": model, "messages": [{"role": "user", "content": "hi"}]}))
            .send()
            .await
            .expect("the daemon answers");
        let status = reply.status().as_u16();
        (status, reply.text().await.expect("a body"))
    }

    /// The advice of every active item about a login or a model on it.
    async fn advice(&self) -> Vec<(String, String)> {
        let text = self.get("/status/attention").await.expect("the list");
        let list: Value = serde_json::from_str(&text).expect("JSON");
        let items = list["data"]["items"].as_array().expect("items").clone();
        items
            .iter()
            .filter(|item| item["state"] == "active" && item["kind"] != "pool_empty")
            .map(|item| {
                let shown = item["remediation"].as_str().or(item["fix"].as_str());
                (
                    item["key"].as_str().unwrap_or_default().to_string(),
                    shown.unwrap_or_default().to_string(),
                )
            })
            .collect()
    }

    /// Whether every login serves and every model is loaded.
    async fn is_back(&self) -> bool {
        self.ask("m-direct").await.0 == 200
            && self.ask("m-pooled").await.0 == 200
            && self.advice().await.is_empty()
    }

    async fn until_back(&self, case: &str) {
        let until = Instant::now() + WAIT;
        while !self.is_back().await {
            assert!(
                Instant::now() < until,
                "{case}: {:?}, {:#?}",
                self.advice().await,
                self.lines()
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Wait until the items about a known login are `expected`.
    async fn until_advice(&self, case: &str, expected: &[(String, String)]) {
        let until = Instant::now() + WAIT;
        loop {
            let mut items = self.advice().await;
            keep_known_logins(&mut items);
            if items == expected {
                return;
            }
            assert!(Instant::now() < until, "{case}: {items:#?}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    #[cfg(unix)]
    /// The first log line after the first `from` that holds `text`.
    async fn until_line(&self, from: usize, text: &str) -> String {
        let until = Instant::now() + WAIT;
        loop {
            let lines = self.lines();
            if let Some(line) = lines[from..].iter().find(|line| line.contains(text)) {
                return line.clone();
            }
            assert!(Instant::now() < until, "no {text}: {lines:#?}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    #[cfg(unix)]
    fn hang_up(&self) {
        use nix::sys::signal::{Signal, kill};
        use nix::unistd::Pid;

        kill(Pid::from_raw(self.child.id().cast_signed()), Signal::SIGHUP).expect("SIGHUP");
    }

    fn doctor(&self, args: &[&str]) -> String {
        let output = routectl(self.home.path())
            .arg("doctor")
            .args(args)
            .output()
            .expect("run doctor");
        String::from_utf8(output.stdout).expect("UTF-8")
    }
}

/// The items of a daemon that could not read the file when it started, but for
/// the loopback logins: `routectl login` knows no such provider, so their
/// advice is another one whatever the file holds.
fn items_with(advice: &str) -> Vec<(String, String)> {
    [
        "account_unusable:anthropic",
        "account_unusable:xai",
        "model_not_loaded:codex-one/logins_unreadable",
    ]
    .map(|key| (key.to_string(), advice.to_string()))
    .to_vec()
}

fn keep_known_logins(items: &mut Vec<(String, String)>) {
    items.retain(|(key, _)| !key.starts_with("doctor_failure:") && !key.contains("test-loopback"));
    items.sort();
}

struct Spoiled {
    case: &'static str,
    spoil: fn(&Path),
    /// Shown by the daemon, and by doctor's own check.
    advice: [&'static str; 2],
    class: &'static str,
    /// Only the mode of the file is wrong.
    is_closed: bool,
}

#[cfg(unix)]
const COULD_NOT_READ: &str = "oauth credentials file (credentials.json) could not be read";

fn spoiled() -> Vec<Spoiled> {
    vec![
        Spoiled {
            case: "damaged",
            spoil: |path| write_logins(path, "{\"schema_version\": 1,"),
            advice: [DAMAGED; 2],
            class: "oauth credentials file (credentials.json) is corrupted",
            is_closed: false,
        },
        Spoiled {
            case: "another version",
            spoil: |path| write_logins(path, "{\"schema_version\": 99, \"providers\": {}}"),
            advice: [OTHER_VERSION; 2],
            class: "credentials store schema is v99; this binary expects v1",
            is_closed: false,
        },
        // Windows refuses to open a folder, as it does a closed file.
        #[cfg(unix)]
        Spoiled {
            case: "no regular file",
            spoil: |path| {
                std::fs::remove_file(path).expect("remove");
                std::fs::create_dir(path).expect("a folder in its place");
            },
            advice: [DAMAGED; 2],
            class: COULD_NOT_READ,
            is_closed: false,
        },
        #[cfg(unix)]
        Spoiled {
            case: "open to others",
            spoil: |path| set_mode(path, 0o644),
            advice: [NOT_PERMITTED_SINCE_START, NOT_PERMITTED],
            class: COULD_NOT_READ,
            is_closed: true,
        },
        #[cfg(unix)]
        Spoiled {
            case: "open denied",
            spoil: |path| set_mode(path, 0),
            advice: [NOT_PERMITTED_SINCE_START, NOT_PERMITTED],
            class: COULD_NOT_READ,
            is_closed: true,
        },
    ]
}

/// Whether this user can open a file whatever its mode, as root can.
fn ignores_modes() -> bool {
    let file = tempfile::NamedTempFile::new().expect("a file");
    set_mode(file.path(), 0);
    std::fs::File::open(file.path()).is_ok()
}

#[tokio::test]
async fn every_place_gives_the_advice_of_the_cause_and_only_doctor_s_terminal_the_location() {
    for row in spoiled() {
        let case = row.case;
        if case == "open denied" && ignores_modes() {
            continue;
        }
        // Arrange
        let gateway = Gateway::start(row.spoil).await;
        let lines_before = gateway.lines().len();

        // Act
        let answers = [gateway.ask("m-direct").await, gateway.ask("m-pooled").await];
        let request_log = gateway.lines().split_off(lines_before).join("\n");
        let mut items = gateway.advice().await;
        let doctor = gateway.doctor(&[]);
        let json = gateway.doctor(&["--json"]);
        let served = gateway.get("/status/doctor").await.expect("served");
        let accounts = gateway.get("/status/accounts").await.expect("accounts");

        // Assert
        keep_known_logins(&mut items);
        assert_eq!(items, items_with(row.advice[0]), "{case}");
        assert!(accounts.contains(row.advice[0]), "{case}: {accounts}");
        let own_check = doctor
            .split_once("[Provider activation]")
            .expect("the checks")
            .1;
        let finding = format!(
            "  FAIL oauth credentials: credential store could not be opened: {}\n       fix: {}\n",
            row.class, row.advice[1]
        );
        assert!(own_check.contains(&finding), "{case}: {own_check}");
        assert_eq!(
            own_check.matches(row.advice[1]).count(),
            5,
            "{case}: the store, three provider entries and the routed provider: {own_check}"
        );
        assert!(
            !own_check.contains("run `routectl login"),
            "{case}: {own_check}"
        );
        let location = format!("       file: {}\n", gateway.credentials().display());
        assert_eq!(
            own_check.matches(&location).count(),
            1,
            "{case}: {own_check}"
        );
        for (status, body) in &answers {
            assert_eq!(*status, 503, "{case}: {body}");
            assert!(!body.contains(FOLDER), "{case}: {body}");
        }
        for (name, shown) in [
            ("the log of the requests", &request_log),
            ("doctor --json", &json),
            ("/status/doctor", &served),
            ("/status/accounts", &accounts),
        ] {
            assert!(!shown.contains(FOLDER), "{case}, {name}: {shown}");
        }
        assert!(
            json.contains("oauth credentials"),
            "control, {case}: {json}"
        );
        assert!(served.contains("oauth credentials"), "control, {case}");
        // Readable again, for the scratch folder's removal.
        set_mode(&gateway.credentials(), 0o700);
    }
}

#[tokio::test]
async fn a_repaired_file_brings_every_login_back_without_a_restart() {
    for row in spoiled() {
        if row.is_closed {
            continue;
        }
        // Arrange
        let gateway = Gateway::start(row.spoil).await;
        assert!(!gateway.is_back().await, "{}: premise", row.case);

        // Act: the logins are the ones stored before the damage.
        let credentials = gateway.credentials();
        if credentials.is_dir() {
            std::fs::remove_dir(&credentials).expect("remove the folder");
        }
        write_logins(&credentials, &logins());

        // Assert
        gateway.until_back(row.case).await;
    }
}

/// A change of the permissions alone is no change of the content.
#[cfg(unix)]
#[tokio::test]
async fn corrected_permissions_are_noticed_at_a_restart_or_sighup_only() {
    for mode in [0o644, 0] {
        if mode == 0 && ignores_modes() {
            continue;
        }
        // Arrange
        let gateway = Gateway::start(|path| set_mode(path, mode)).await;

        // Act
        set_mode(&gateway.credentials(), 0o600);
        tokio::time::sleep(WATCH_WOULD_HAVE_FIRED).await;
        let mut after_the_change = gateway.advice().await;
        let answer = gateway.ask("m-direct").await.0;
        gateway.hang_up();

        // Assert
        keep_known_logins(&mut after_the_change);
        assert_eq!(after_the_change, items_with(NOT_PERMITTED_SINCE_START));
        assert_eq!(answer, 503, "mode {mode:o}");
        gateway.until_back("after SIGHUP").await;
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_file_closed_to_a_running_gateway_leaves_its_logins_serving_and_asks_for_no_restart() {
    // Arrange
    let gateway = Gateway::start(|_| {}).await;
    gateway.until_back("premise").await;

    // Act
    set_mode(&gateway.credentials(), 0o644);
    gateway.hang_up();
    let until = Instant::now() + WAIT;
    while !gateway
        .lines()
        .iter()
        .any(|line| line.contains("credentials reload failed"))
    {
        assert!(Instant::now() < until, "{:#?}", gateway.lines());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Assert
    assert_eq!(gateway.ask("m-direct").await.0, 200);
    assert_eq!(gateway.ask("m-pooled").await.0, 200);
    let items = gateway.advice().await;
    let own_check = (
        "doctor_failure:auth/oauth credentials".to_string(),
        NOT_PERMITTED.to_string(),
    );
    assert_eq!(items, [own_check]);
    let doctor = gateway.doctor(&[]);
    assert!(doctor.contains(NOT_PERMITTED), "{doctor}");
    assert!(!doctor.contains("restart routectl"), "{doctor}");
}

#[cfg(unix)]
#[tokio::test]
async fn a_gateway_that_never_read_its_file_gives_the_advice_of_the_file_that_is_there_now() {
    // Damaged at the start, then a good file that others can read.
    let gateway = Gateway::start(|path| write_logins(path, DAMAGED_TEXT)).await;
    gateway
        .until_advice("damaged at the start", &items_with(DAMAGED))
        .await;
    replace(&gateway.credentials(), &logins(), 0o644);
    let closed = items_with(NOT_PERMITTED_SINCE_START);
    gateway.until_advice("replaced, mode 644", &closed).await;
    let before = gateway.lines().len();
    gateway.hang_up();
    let skipped = gateway.until_line(before, "skipping provider").await;
    assert!(skipped.contains("could not be read"), "{skipped}");
    assert!(!skipped.contains("reloads without restart"), "{skipped}");
    assert!(!skipped.contains(FOLDER), "{skipped}");
    set_mode(&gateway.credentials(), 0o600);
    tokio::time::sleep(WATCH_WOULD_HAVE_FIRED).await;
    gateway.until_advice("corrected to 600", &closed).await;
    gateway.hang_up();
    gateway.until_back("after SIGHUP").await;

    // Closed at the start, then damaged.
    let gateway = Gateway::start(|path| set_mode(path, 0o644)).await;
    gateway.until_advice("closed at the start", &closed).await;
    replace(&gateway.credentials(), DAMAGED_TEXT, 0o600);
    gateway
        .until_advice("then damaged", &items_with(DAMAGED))
        .await;
    replace(&gateway.credentials(), &logins(), 0o600);
    gateway.until_back("repaired").await;
}

#[tokio::test]
async fn a_missing_login_is_no_reason_to_sign_in_while_the_file_cannot_be_read() {
    let missing = |xai: &str, codex: &str| {
        [
            ("account_unusable:xai", xai),
            ("model_not_loaded:codex-one/login_not_stored", codex),
        ]
        .map(|(key, advice)| (key.to_string(), advice.to_string()))
    };
    let sign_in = missing("routectl login xai", "routectl login codex");
    for (case, text, mode, advice) in [
        ("damaged", DAMAGED_TEXT.to_string(), 0o600, DAMAGED),
        #[cfg(unix)]
        ("closed", logins_with_two_missing(), 0o644, NOT_PERMITTED),
    ] {
        // Arrange
        let gateway = Gateway::start(|path| write_logins(path, &logins_with_two_missing())).await;
        gateway.until_advice(case, &sign_in).await;

        // Act
        replace(&gateway.credentials(), &text, mode);

        // Assert
        gateway.until_advice(case, &missing(advice, advice)).await;
        assert_eq!(gateway.ask("m-direct").await.0, 200, "{case}");
        assert_eq!(gateway.ask("m-pooled").await.0, 200, "{case}");
        replace(&gateway.credentials(), &logins_with_two_missing(), 0o600);
        gateway.until_advice("repaired", &sign_in).await;
        replace(&gateway.credentials(), &logins(), 0o600);
        gateway.until_back(case).await;
    }
}
