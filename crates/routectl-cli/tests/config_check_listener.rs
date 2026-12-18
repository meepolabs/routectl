//! `routectl config check` resolves `[server.auth].tokens` the way `serve`
//! does at startup, through the real binary: the exit code, the entry-indexed
//! error line, and what the output must never carry.
//!
//! Every variable a case needs is set or removed on the spawned command only;
//! this process's own environment is never changed.

use std::path::{Path, PathBuf};
use std::process::Command;

use routectl_router::CURRENT_CONFIG_VERSION as CURRENT;

/// A variable name no environment sets: the unset-reference fixture.
const UNSET_NAME: &str = "ROUTECTL_TEST_LISTENER_CANARY_UNSET";
/// The variable a case sets on the spawned command only.
const SET_NAME: &str = "ROUTECTL_TEST_LISTENER_CANARY_SET";
/// The value `SET_NAME` carries in the valid rows.
const TOKEN_VALUE: &str = "listener-canary-token-value-5d1e";

struct Run {
    code: i32,
    stdout: String,
    stderr: String,
}

impl Run {
    fn combined(&self) -> String {
        format!("{}\n{}", self.stdout, self.stderr)
    }
}

/// Write `config.toml` under `dir` with `tokens` as the `[server.auth]`
/// list (no block at all when `None`) and `extra` appended verbatim.
fn write_config(dir: &Path, tokens: Option<&[String]>, extra: &str) -> PathBuf {
    let mut text = format!("version = {CURRENT}\n");
    if let Some(tokens) = tokens {
        text.push_str(&format!("[server.auth]\ntokens = {}\n", toml_array(tokens)));
    }
    text.push_str(extra);
    let path = dir.join("config.toml");
    std::fs::write(&path, text).expect("write config");
    path
}

/// `value` as a TOML string, escaped by the TOML serializer.
fn toml_string(value: &str) -> String {
    toml::Value::String(value.to_string()).to_string()
}

/// `values` as a TOML array of strings.
fn toml_array(values: &[String]) -> String {
    let items: Vec<String> = values.iter().map(|v| toml_string(v)).collect();
    format!("[{}]", items.join(", "))
}

/// A token holding TOML's escape and quote characters, as a Windows path or
/// an operator's value can, is written so the parser reads back the same text.
#[test]
fn write_config_round_trips_backslash_and_quote_in_a_token() {
    let tmp = tempfile::tempdir().unwrap();
    let tokens = vec![
        r"file://C:\Users\canary\token".to_string(),
        r#"env://A"B\C'D"#.to_string(),
    ];

    let path = write_config(tmp.path(), Some(&tokens), "");

    let text = std::fs::read_to_string(path).expect("read config");
    let doc: toml::Table = text.parse().expect("written config parses as TOML");
    let read: Vec<&str> = doc["server"]["auth"]["tokens"]
        .as_array()
        .expect("tokens array")
        .iter()
        .map(|v| v.as_str().expect("string token"))
        .collect();
    assert_eq!(read, tokens);
}

/// Write `contents` to a 0600 file under `dir` and return its `file://` URI.
fn token_file(dir: &Path, name: &str, contents: &str) -> String {
    let path = dir.join(name);
    std::fs::write(&path, contents).expect("write token file");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("chmod 600");
    }
    format!("file://{}", path.display())
}

/// Run `routectl --config <config> <args...>` with HOME and XDG_CONFIG_HOME at
/// `dir`, the default log filter without colour, `UNSET_NAME` and
/// `PROVIDER_UNSET_NAME` removed and `SET_NAME` set to
/// `set_value` (removed when `None`).
fn routectl(dir: &Path, config: &Path, args: &[&str], set_value: Option<&str>) -> Run {
    let mut command = Command::new(env!("CARGO_BIN_EXE_routectl"));
    command
        .env("XDG_CONFIG_HOME", dir)
        .env("HOME", dir)
        .env_remove("APPDATA")
        .env("NO_COLOR", "1")
        .env_remove("ROUTECTL_LOG")
        .env_remove("RUST_LOG")
        .env_remove(UNSET_NAME)
        .env_remove(PROVIDER_UNSET_NAME)
        .arg("--config")
        .arg(config)
        .args(args);
    match set_value {
        Some(value) => command.env(SET_NAME, value),
        None => command.env_remove(SET_NAME),
    };
    let out = command.output().expect("spawn routectl binary");
    Run {
        code: out.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

fn check(dir: &Path, tokens: Option<&[String]>, set_value: Option<&str>) -> Run {
    let config = write_config(dir, tokens, "");
    routectl(dir, &config, &["config", "check"], set_value)
}

/// The startup-only lines `serve` logs about listener auth.
const STARTUP_AUTH_LINES: &[&str] = &["listener auth enabled", "listener auth off"];

fn assert_no_startup_auth_line(row: &str, run: &Run) {
    for line in STARTUP_AUTH_LINES {
        assert!(
            !run.combined().contains(line),
            "{row}: check logged a startup line ({line})"
        );
    }
}

/// (row, tokens, `SET_NAME` value, failing entry, text the line must carry)
type RefusedRow<'a> = (&'a str, Vec<String>, Option<&'a str>, &'a str, &'a str);

#[test]
fn config_check_refuses_each_unusable_listener_token_by_entry() {
    let tmp = tempfile::tempdir().unwrap();
    let empty_file = token_file(tmp.path(), "empty-token", "");
    let blank_file = token_file(tmp.path(), "blank-token", "   \n");
    let missing_file = format!("file://{}", tmp.path().join("absent-token").display());
    let valid = format!("env://{SET_NAME}");
    let rows: Vec<RefusedRow> = vec![
        (
            "unset env",
            vec![format!("env://{UNSET_NAME}")],
            None,
            "#1",
            "scheme `env://`",
        ),
        (
            "empty env",
            vec![valid.clone()],
            Some(""),
            "#1",
            "empty token",
        ),
        (
            "blank env",
            vec![valid.clone()],
            Some("  \t "),
            "#1",
            "empty token",
        ),
        ("empty file", vec![empty_file], None, "#1", "empty token"),
        ("blank file", vec![blank_file], None, "#1", "empty token"),
        (
            "missing file",
            vec![missing_file],
            None,
            "#1",
            "scheme `file://`",
        ),
        (
            "directory",
            vec![format!("file://{}", tmp.path().display())],
            None,
            "#1",
            "scheme `file://`",
        ),
        (
            "env without name",
            vec!["env://".into()],
            None,
            "#1",
            "missing variable name",
        ),
        (
            "relative file",
            vec!["file://relative/token".into()],
            None,
            "#1",
            "absolute path",
        ),
        (
            "no scheme",
            vec![TOKEN_VALUE.into()],
            None,
            "#1",
            "unrecognized secret URI scheme",
        ),
        (
            "literal",
            vec![format!("literal:{TOKEN_VALUE}")],
            None,
            "#1",
            "not accepted",
        ),
        (
            "oauth",
            vec!["oauth://anthropic".into()],
            None,
            "#1",
            "scheme `oauth://`",
        ),
        (
            "later entry",
            vec![valid.clone(), format!("env://{UNSET_NAME}")],
            Some(TOKEN_VALUE),
            "#2",
            "scheme `env://`",
        ),
        #[cfg(unix)]
        (
            "permissive file",
            vec![format!(
                "file://{}",
                permissive_file(tmp.path(), "open-token").display()
            )],
            None,
            "#1",
            "scheme `file://`",
        ),
    ];

    for (row, tokens, set_value, entry, reason) in rows {
        let run = check(tmp.path(), Some(&tokens), set_value);

        assert_eq!(run.code, 1, "{row}: check must fail: {}", run.combined());
        let line = run
            .stdout
            .lines()
            .find(|l| l.contains("[server.auth].tokens entry"))
            .unwrap_or_else(|| panic!("{row}: no listener token line: {}", run.stdout));
        assert!(line.contains(&format!("entry {entry}:")), "{row}: {line}");
        assert!(line.contains(reason), "{row}: {line}");
        assert!(run.stdout.contains("errors (1):"), "{row}: {}", run.stdout);
        assert_no_startup_auth_line(row, &run);
    }
}

#[test]
fn config_check_accepts_usable_listener_tokens_and_auth_off() {
    let tmp = tempfile::tempdir().unwrap();
    let file = token_file(tmp.path(), "token", &format!("{TOKEN_VALUE}\n"));
    let rows: Vec<(&str, Option<Vec<String>>)> = vec![
        ("env", Some(vec![format!("env://{SET_NAME}")])),
        ("file", Some(vec![file])),
        (
            "env and file",
            Some(vec![
                format!("env://{SET_NAME}"),
                token_file(tmp.path(), "t2", "x"),
            ]),
        ),
        ("auth block absent", None),
        ("empty token list", Some(vec![])),
    ];

    for (row, tokens) in rows {
        let run = check(tmp.path(), tokens.as_deref(), Some(TOKEN_VALUE));

        assert_eq!(run.code, 0, "{row}: {}", run.combined());
        assert!(run.stdout.contains("\nok."), "{row}: {}", run.stdout);
        assert!(
            !run.combined().contains(TOKEN_VALUE),
            "{row}: value printed"
        );
        assert_no_startup_auth_line(row, &run);
    }
}

/// Text after `env://` that is not a variable name; the store shows a fixed
/// phrase in its place.
const NON_NAME: &str = "listener-canary-not-a-name";
/// The contents of a readable token file that precedes a failing entry.
const FILE_CONTENTS: &str = "listener-canary-file-contents-9a2c";

/// (row, tokens, `SET_NAME` value, canaries neither stream may carry)
type CanaryRow<'a> = (&'a str, Vec<String>, Option<&'a str>, &'a [&'a str]);

/// What a failing listener entry never prints on either stream: a token value,
/// a raw entry or URI, or a token file's contents.
#[test]
fn config_check_listener_output_carries_no_token_value_or_raw_entry() {
    let tmp = tempfile::tempdir().unwrap();
    let readable = token_file(tmp.path(), "readable", FILE_CONTENTS);
    let unset = format!("env://{UNSET_NAME}");
    let rows: Vec<CanaryRow> = vec![
        ("no scheme", vec![TOKEN_VALUE.into()], None, &[TOKEN_VALUE]),
        (
            "literal",
            vec![format!("literal:{TOKEN_VALUE}")],
            None,
            &[TOKEN_VALUE],
        ),
        (
            "non-name env",
            vec![format!("env://{NON_NAME}")],
            None,
            &[NON_NAME],
        ),
        (
            "resolved env then unset",
            vec![format!("env://{SET_NAME}"), unset.clone()],
            Some(TOKEN_VALUE),
            &[TOKEN_VALUE],
        ),
        (
            "resolved file then unset",
            vec![readable, unset],
            None,
            &[FILE_CONTENTS],
        ),
    ];

    for (row, tokens, set_value, canaries) in rows {
        let run = check(tmp.path(), Some(&tokens), set_value);

        assert_eq!(run.code, 1, "{row}");
        for canary in canaries {
            assert!(!run.stdout.contains(canary), "{row}: canary on stdout");
            assert!(!run.stderr.contains(canary), "{row}: canary on stderr");
        }
    }
}

/// A provider whose key is read from `secret` and whose name is
/// `PROVIDER_NAME`, routed by the default alias.
fn provider_block(secret: &str) -> String {
    let credential = toml_string(secret);
    format!(
        "[providers.{PROVIDER_NAME}]\n\
         format = \"openai-chat\"\n\
         base_url = \"http://127.0.0.1:1/v1\"\n\
         credential = {credential}\n\
         auth = \"bearer\"\n\
         [models.m]\n\
         provider = \"{PROVIDER_NAME}\"\n\
         upstream = \"gpt-4o\"\n\
         [aliases]\n\
         default = \"m\"\n"
    )
}

/// The provider name, which the check report prints on stdout.
const PROVIDER_NAME: &str = "canary-provider-7b3e";
/// A provider key variable no environment sets.
const PROVIDER_UNSET_NAME: &str = "ROUTECTL_TEST_PROVIDER_CANARY_UNSET";

/// Every log line the run wrote at WARN, from the level on: the timestamp
/// before it differs per run.
fn warn_lines(stderr: &str) -> Vec<String> {
    stderr
        .lines()
        .filter_map(|l| l.find("WARN ").map(|at| l[at..].to_string()))
        .collect()
}

/// The store's resolution warning for an unset variable, as startup and the
/// provider path log it.
fn unset_var_warn(name: &str) -> String {
    format!(
        "WARN routectl_auth::memory_store: secret resolution failed scheme=\"env://\" var={name} reason=\"not set\""
    )
}

/// The store's resolution warning for a file that cannot be opened.
fn missing_file_warn(path: &Path) -> String {
    let error = std::fs::File::open(path).expect_err("the fixture path is absent");
    format!(
        "WARN routectl_auth::memory_store: secret resolution failed scheme=\"file://\" path={} reason=\"open failed\" error={error}",
        path.display()
    )
}

/// (row, listener canary, listener token, provider canary, provider ref)
type NameRow = (&'static str, String, String, String, String);

/// A file `file://` reads but refuses: group and other readable.
#[cfg(unix)]
fn permissive_file(dir: &Path, name: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(name);
    std::fs::write(&path, "canary-permissive-contents").expect("write permissive file");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).expect("chmod 644");
    path
}

/// A directory, which `file://` refuses as not a regular file.
fn directory(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::create_dir_all(&path).expect("create directory");
    path
}

fn file_name_row(row: &'static str, listener: &Path, provider: &Path) -> NameRow {
    (
        row,
        listener.display().to_string(),
        format!("file://{}", listener.display()),
        provider.display().to_string(),
        format!("file://{}", provider.display()),
    )
}

fn name_rows(dir: &Path) -> Vec<NameRow> {
    let listener_path = dir.join("absent-listener-canary-token");
    let provider_path = dir.join("absent-provider-canary-key");
    vec![
        (
            "unset env",
            UNSET_NAME.to_string(),
            format!("env://{UNSET_NAME}"),
            PROVIDER_UNSET_NAME.to_string(),
            format!("env://{PROVIDER_UNSET_NAME}"),
        ),
        (
            "missing file",
            listener_path.display().to_string(),
            format!("file://{}", listener_path.display()),
            provider_path.display().to_string(),
            format!("file://{}", provider_path.display()),
        ),
        file_name_row(
            "not a regular file",
            &directory(dir, "dir-listener-canary-token"),
            &directory(dir, "dir-provider-canary-key"),
        ),
        #[cfg(unix)]
        file_name_row(
            "permissive file",
            &permissive_file(dir, "open-listener-canary-token"),
            &permissive_file(dir, "open-provider-canary-key"),
        ),
    ]
}

/// A failing listener entry names neither its variable nor its file path on
/// either stream. The same run carries a failing provider reference, whose
/// name or path reaches stderr through the provider warning, and the
/// provider's name reaches stdout: both streams are shown to carry a planted
/// canary, so their silence about the listener one is not an empty capture.
#[test]
fn config_check_streams_never_name_a_listener_variable_or_path() {
    let tmp = tempfile::tempdir().unwrap();
    for (row, listener_canary, token, provider_canary, provider_ref) in name_rows(tmp.path()) {
        let config = write_config(tmp.path(), Some(&[token]), &provider_block(&provider_ref));

        let run = routectl(tmp.path(), &config, &["config", "check"], None);

        assert_eq!(run.code, 1, "{row}: {}", run.combined());
        assert!(
            run.stdout.contains("[server.auth].tokens entry #1:"),
            "{row}: {}",
            run.stdout
        );
        assert!(
            run.stdout.contains(PROVIDER_NAME),
            "{row}: control, stdout carries the planted provider name: {}",
            run.stdout
        );
        assert!(
            run.stderr.contains(&provider_canary),
            "{row}: control, stderr carries the provider warning: {}",
            run.stderr
        );
        assert!(
            !run.stdout.contains(&listener_canary),
            "{row}: listener variable or path on stdout: {}",
            run.stdout
        );
        assert!(
            !run.stderr.contains(&listener_canary),
            "{row}: listener variable or path on stderr: {}",
            run.stderr
        );
    }
}

/// The provider path's resolution warning in `config check` is the store's
/// own line, unchanged.
#[test]
fn config_check_keeps_the_provider_resolution_warning() {
    let tmp = tempfile::tempdir().unwrap();
    let provider_path = tmp.path().join("absent-provider-canary-key");
    for (row, provider_ref, expected) in [
        (
            "unset env",
            format!("env://{PROVIDER_UNSET_NAME}"),
            unset_var_warn(PROVIDER_UNSET_NAME),
        ),
        (
            "missing file",
            format!("file://{}", provider_path.display()),
            missing_file_warn(&provider_path),
        ),
    ] {
        let config = write_config(tmp.path(), None, &provider_block(&provider_ref));

        let run = routectl(tmp.path(), &config, &["config", "check"], None);

        assert_eq!(warn_lines(&run.stderr), vec![expected], "{row}");
    }
}

/// `serve` refusing the same failing listener entry logs the store's
/// resolution warning, naming the variable or path, then refuses by entry.
#[test]
fn serve_keeps_the_listener_resolution_warning() {
    let tmp = tempfile::tempdir().unwrap();
    let listener_path = tmp.path().join("absent-listener-canary-token");
    let server = "[server]\nhost = \"127.0.0.1\"\nport = 0\n";
    for (row, token, expected) in [
        (
            "unset env",
            format!("env://{UNSET_NAME}"),
            unset_var_warn(UNSET_NAME),
        ),
        (
            "missing file",
            format!("file://{}", listener_path.display()),
            missing_file_warn(&listener_path),
        ),
    ] {
        let config = write_config(
            tmp.path(),
            None,
            &format!("{server}[server.auth]\ntokens = {}\n", toml_array(&[token])),
        );

        let run = routectl(tmp.path(), &config, &["serve"], None);

        assert_eq!(run.code, 1, "{row}: {}", run.combined());
        assert_eq!(warn_lines(&run.stderr), vec![expected], "{row}");
        assert!(
            run.stderr
                .contains("error: config: [server.auth].tokens entry #1: auth: "),
            "{row}: {}",
            run.stderr
        );
    }
}

/// A listener failure is reported beside the existing provider findings,
/// never in place of them.
#[test]
fn config_check_reports_listener_and_provider_errors_together() {
    let tmp = tempfile::tempdir().unwrap();
    let model = "[models.m]\nprovider = \"ghost\"\nupstream = \"x\"\n";
    let config = write_config(tmp.path(), Some(&[format!("env://{UNSET_NAME}")]), model);

    let run = routectl(tmp.path(), &config, &["config", "check"], None);

    assert_eq!(run.code, 1, "{}", run.combined());
    assert!(run.stdout.contains("errors (2):"), "{}", run.stdout);
    assert!(
        run.stdout
            .contains("references unknown provider or pool `ghost`"),
        "{}",
        run.stdout
    );
    assert!(
        run.stdout.contains("[server.auth].tokens entry #1:"),
        "{}",
        run.stdout
    );
}

/// How long one `config check` run may take before the test calls it hung.
#[cfg(unix)]
const CHECK_DEADLINE: std::time::Duration = std::time::Duration::from_secs(20);

/// `routectl --config <config> config check`, killed and reported as hung if
/// it has not exited by `CHECK_DEADLINE`.
#[cfg(unix)]
fn check_within_deadline(row: &str, dir: &Path, config: &Path) -> Run {
    use std::io::Read;

    let mut child = Command::new(env!("CARGO_BIN_EXE_routectl"))
        .env("XDG_CONFIG_HOME", dir)
        .env("HOME", dir)
        .env("NO_COLOR", "1")
        .env_remove("ROUTECTL_LOG")
        .env_remove("RUST_LOG")
        .arg("--config")
        .arg(config)
        .args(["config", "check"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn routectl binary");
    let deadline = std::time::Instant::now() + CHECK_DEADLINE;
    let status = loop {
        if let Some(status) = child.try_wait().expect("poll child") {
            break status;
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("{row}: config check still running after {CHECK_DEADLINE:?}");
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    let mut stdout = String::new();
    let mut stderr = String::new();
    child
        .stdout
        .take()
        .expect("stdout")
        .read_to_string(&mut stdout)
        .expect("read stdout");
    child
        .stderr
        .take()
        .expect("stderr")
        .read_to_string(&mut stderr)
        .expect("read stderr");
    Run {
        code: status.code().unwrap_or(-1),
        stdout,
        stderr,
    }
}

#[cfg(unix)]
fn make_fifo(path: &Path) {
    use std::os::unix::ffi::OsStrExt;

    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).expect("no NUL in path");
    // SAFETY: `c_path` is a valid NUL-terminated string that outlives the call.
    let rc = unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) };
    assert_eq!(rc, 0, "mkfifo: {}", std::io::Error::last_os_error());
}

/// A listener token naming a FIFO with no writer is refused by entry and
/// scheme without waiting for a writer, and neither stream names the path.
/// A readable token file in the same layout is accepted with quiet output.
#[cfg(unix)]
#[test]
fn config_check_refuses_a_fifo_listener_token_without_blocking() {
    let tmp = tempfile::tempdir().unwrap();
    let fifo = tmp.path().join("fifo-listener-canary-token");
    make_fifo(&fifo);
    let regular = token_file(tmp.path(), "regular-listener-canary-token", "tok");
    let fifo_uri = format!("file://{}", fifo.display());
    let refused = write_config(tmp.path(), Some(&[fifo_uri]), "");

    let run = check_within_deadline("fifo", tmp.path(), &refused);

    assert_eq!(run.code, 1, "{}", run.combined());
    assert!(
        run.stdout.contains(
            "[server.auth].tokens entry #1: cannot resolve secret-ref (scheme `file://`)"
        ),
        "{}",
        run.stdout
    );
    assert!(
        !run.stdout.contains("fifo-listener-canary"),
        "path on stdout"
    );
    assert!(
        !run.stderr.contains("fifo-listener-canary"),
        "path on stderr"
    );

    let accepted = write_config(tmp.path(), Some(&[regular]), "");

    let run = check_within_deadline("regular file", tmp.path(), &accepted);

    assert_eq!(run.code, 0, "{}", run.combined());
    assert!(run.stdout.contains("\nok."), "{}", run.stdout);
    assert!(warn_lines(&run.stderr).is_empty(), "{}", run.stderr);
}
