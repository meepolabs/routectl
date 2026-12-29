//! Real-binary pins of what `provider probe` does with its config file: one
//! that is there but does not load is reported and exits 1, in the text form
//! and in `--json`, with or without a provider name, and shows no config
//! value; no file at all, or one that only fails validation, is not a load
//! failure.
//!
//! Every spawn scopes the config folder to a tempdir. No case configures a
//! provider that would be called over the network.

#[path = "common/bounded_child.rs"]
mod bounded_child;

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use bounded_child::run_to_exit;
use routectl_router::CURRENT_CONFIG_VERSION as CURRENT;
use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_routectl");

/// Planted in every broken file; must reach neither stream.
const SECRET: &str = "sk-planted-not-real-7Qx2";

const PARSE_ERROR: &str = "TOML parse error at line";
const UNREADABLE: &str = "the config file could not be read";

struct Run {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl Run {
    fn context(&self) -> String {
        format!(
            "exit={:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            self.code, self.stdout, self.stderr
        )
    }

    fn json(&self) -> Value {
        serde_json::from_str(&self.stdout)
            .unwrap_or_else(|e| panic!("stdout must be one JSON document: {e}\n{}", self.context()))
    }
}

/// `routectl [--config <config>] provider probe <args>` with the config
/// folder under `xdg`.
fn probe(xdg: &Path, config: Option<&Path>, args: &[&str]) -> Run {
    let mut command = Command::new(BIN);
    if let Some(config) = config {
        command.arg("--config").arg(config);
    }
    command
        .args(["provider", "probe"])
        .args(args)
        .env("XDG_CONFIG_HOME", xdg)
        .env("HOME", xdg)
        .env_remove("APPDATA")
        .env_remove("ROUTECTL_CONFIG")
        .env_remove("ROUTECTL_LOG")
        .stdin(Stdio::null());
    let out = run_to_exit(&mut command);
    Run {
        code: out.status.code(),
        stdout: String::from_utf8(out.stdout).expect("stdout is UTF-8"),
        stderr: String::from_utf8(out.stderr).expect("stderr is UTF-8"),
    }
}

struct Broken {
    name: &'static str,
    path: PathBuf,
    /// Text the report must hold.
    says: &'static str,
}

/// One config per way a file that is there can fail to load.
fn broken_configs(dir: &Path) -> Vec<Broken> {
    let texts: [(&str, String, &str); 8] = [
        (
            "bad-toml",
            format!("version = {CURRENT}\n[server]\nhost = \"{SECRET}\n"),
            PARSE_ERROR,
        ),
        (
            "wrong-type",
            format!("version = {CURRENT}\n[server]\nport = \"{SECRET}\"\n"),
            "value rejected for field `port`",
        ),
        (
            "unknown-key",
            format!("version = {CURRENT}\n[server]\n\"{SECRET}\" = \"{SECRET}\"\n"),
            "unknown field rejected",
        ),
        (
            "unknown-variant",
            format!("version = {CURRENT}\n[providers.p]\nformat = \"{SECRET}\"\n"),
            PARSE_ERROR,
        ),
        (
            "old-version",
            format!("version = 1\n[providers.p]\ncredential = \"literal:{SECRET}\"\n"),
            "config version 1 is no longer supported",
        ),
        (
            "no-version",
            format!("[providers.p]\ncredential = \"literal:{SECRET}\"\n"),
            "config version missing",
        ),
        (
            "newer-version",
            format!(
                "version = {}\n[providers.p]\ncredential = \"literal:{SECRET}\"\n",
                CURRENT + 1
            ),
            "upgrade routectl",
        ),
        (
            "retired-key",
            format!("version = {CURRENT}\n[cache_pricing]\nx = \"{SECRET}\"\n"),
            "`cache_pricing` is retired",
        ),
    ];
    let mut cases: Vec<Broken> = texts
        .into_iter()
        .map(|(name, text, says)| broken_file(dir, name, text.as_bytes(), says))
        .collect();

    let mut not_utf8 = format!("version = {CURRENT}\n# {SECRET} ").into_bytes();
    not_utf8.push(0xff);
    cases.push(broken_file(dir, "not-utf8", &not_utf8, UNREADABLE));

    let folder = dir.join("folder.toml");
    std::fs::create_dir(&folder).unwrap();
    cases.push(Broken {
        name: "a-folder",
        path: folder,
        says: UNREADABLE,
    });
    #[cfg(unix)]
    cases.extend(broken_unix_configs(dir));
    cases
}

fn broken_file(dir: &Path, name: &'static str, bytes: &[u8], says: &'static str) -> Broken {
    let path = dir.join(format!("{name}.toml"));
    std::fs::write(&path, bytes).unwrap();
    Broken { name, path, says }
}

#[cfg(unix)]
fn broken_unix_configs(dir: &Path) -> Vec<Broken> {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let link = dir.join("dangling-link.toml");
    symlink(dir.join("gone.toml"), &link).unwrap();
    let mut cases = vec![Broken {
        name: "dangling-link",
        path: link,
        says: UNREADABLE,
    }];

    let locked = broken_file(dir, "no-permission", SECRET.as_bytes(), UNREADABLE);
    std::fs::set_permissions(&locked.path, std::fs::Permissions::from_mode(0o000)).unwrap();
    // Root reads the file whatever its mode, so the case does not exist there.
    if std::fs::read(&locked.path).is_err() {
        cases.push(locked);
    }
    cases
}

fn assert_shows_no_secret(case: &str, run: &Run) {
    assert!(
        !run.stdout.contains(SECRET) && !run.stderr.contains(SECRET),
        "{case}: a config value was shown:\n{}",
        run.context()
    );
}

#[test]
fn a_config_that_does_not_load_is_reported_on_stderr_and_exits_1() {
    let dir = tempfile::tempdir().unwrap();
    for case in broken_configs(dir.path()) {
        for args in [&[][..], &["some-provider"][..]] {
            let run = probe(dir.path(), Some(&case.path), args);

            let label = format!("{} {args:?}", case.name);
            assert_shows_no_secret(&label, &run);
            assert_eq!(run.code, Some(1), "{label}: {}", run.context());
            assert_eq!(run.stdout, "", "{label}: {}", run.context());
            assert!(
                run.stderr.starts_with("error: ") && run.stderr.contains(case.says),
                "{label}: stderr must say {:?}:\n{}",
                case.says,
                run.context()
            );
            assert!(
                !run.stderr.contains("no provider named"),
                "{label}: {}",
                run.context()
            );
        }
    }
}

#[test]
fn a_config_that_does_not_load_is_a_failed_finding_in_json_and_exits_1() {
    let dir = tempfile::tempdir().unwrap();
    for case in broken_configs(dir.path()) {
        for args in [&["--json"][..], &["some-provider", "--json"][..]] {
            let run = probe(dir.path(), Some(&case.path), args);

            let label = format!("{} {args:?}", case.name);
            assert_shows_no_secret(&label, &run);
            assert_eq!(run.code, Some(1), "{label}: {}", run.context());
            assert_eq!(run.stderr, "", "{label}: {}", run.context());
            let report = run.json();
            assert_eq!(report["schema_version"], json!(1), "{label}");
            assert_eq!(report["providers"], json!([]), "{label}");
            let findings = report["findings"].as_array().expect("findings array");
            assert_eq!(findings.len(), 1, "{label}: {}", run.context());
            assert_eq!(findings[0]["section"], json!("version"), "{label}");
            assert_eq!(findings[0]["status"], json!("Fail"), "{label}");
            let detail = findings[0]["detail"].as_str().expect("detail text");
            assert!(
                detail.starts_with("config could not be loaded: ") && detail.contains(case.says),
                "{label}: detail must say {:?}: {detail}",
                case.says
            );
        }
    }
}

#[test]
fn a_broken_config_in_the_default_folder_is_reported() {
    let xdg = tempfile::tempdir().unwrap();
    let folder = xdg.path().join("routectl");
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(folder.join("config.toml"), "version = 1\n").unwrap();

    let run = probe(xdg.path(), None, &[]);

    assert_eq!(run.code, Some(1), "{}", run.context());
    assert!(
        run.stderr
            .contains("config version 1 is no longer supported"),
        "{}",
        run.context()
    );
}

#[test]
fn no_config_file_reads_as_no_providers_configured() {
    let xdg = tempfile::tempdir().unwrap();
    let file = xdg.path().join("a-file");
    std::fs::write(&file, "").unwrap();
    let missing = xdg.path().join("missing.toml");
    let under_a_file = file.join("config.toml");
    let rows: [(&str, Option<&Path>); 3] = [
        ("default path", None),
        ("explicit path", Some(&missing)),
        ("explicit path under a file", Some(&under_a_file)),
    ];
    for (name, config) in rows {
        let text = probe(xdg.path(), config, &[]);
        assert_eq!(text.code, Some(0), "{name}: {}", text.context());
        assert_eq!(text.stdout, "no providers configured\n", "{name}");
        assert_eq!(text.stderr, "", "{name}");

        let report = probe(xdg.path(), config, &["--json"]);
        assert_eq!(report.code, Some(0), "{name}: {}", report.context());
        assert_eq!(
            report.json(),
            json!({ "schema_version": 1, "providers": [] }),
            "{name}"
        );

        let named = probe(xdg.path(), config, &["some-provider"]);
        assert_eq!(named.code, Some(1), "{name}: {}", named.context());
        assert!(
            named
                .stderr
                .contains("no provider named `some-provider` is configured"),
            "{name}: {}",
            named.context()
        );
    }
}

#[test]
fn a_config_that_only_fails_validation_is_still_probed() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("invalid.toml");
    std::fs::write(
        &config,
        format!(
            "version = {CURRENT}\n\n\
             [providers.fwd]\n\
             format = \"anthropic-messages\"\n\
             base_url = \"https://api.anthropic.com\"\n\
             credential = \"forwarded\"\n\
             auth = \"bearer\"\n\n\
             [models.sonnet]\n\
             provider = \"fwd\"\n\
             upstream = \"claude-sonnet-4-5\"\n\
             context_window = 0\n"
        ),
    )
    .unwrap();
    let mut check = Command::new(BIN);
    check
        .arg("--config")
        .arg(&config)
        .args(["config", "check"])
        .env("XDG_CONFIG_HOME", dir.path())
        .env("HOME", dir.path())
        .env_remove("ROUTECTL_CONFIG")
        .stdin(Stdio::null());
    let check = run_to_exit(&mut check);
    assert_eq!(check.status.code(), Some(1), "the fixture must be invalid");
    assert!(
        String::from_utf8_lossy(&check.stderr).contains("context_window")
            || String::from_utf8_lossy(&check.stdout).contains("context_window"),
        "the fixture must fail on its zero window"
    );

    let run = probe(dir.path(), Some(&config), &[]);

    assert_eq!(run.code, Some(0), "{}", run.context());
    assert_eq!(run.stdout, "PASS fwd: skipped (forwarded)\n");
}
