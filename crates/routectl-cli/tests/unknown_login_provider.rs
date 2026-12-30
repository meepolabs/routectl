//! A config that names a login provider this build does not know is refused by
//! every command that validates or edits a config, through the real binary. The
//! refusal names the setting; no output repeats the reference's text.

use std::path::Path;
use std::process::Command;

use routectl_router::CURRENT_CONFIG_VERSION as CURRENT;

const STRAY: &str = "stray-provider-text";
const LABEL: &str = "stray-label-text";
const GOOD_CREDENTIAL: &str = "credential = \"oauth://codex\"";

/// The part of every refusal after the setting it names.
const UNKNOWN: &str = "is unknown (known: anthropic, codex, xai, antigravity). \
                       Correct it in the config file.";

struct Run {
    code: i32,
    stdout: String,
    stderr: String,
}

impl Run {
    fn combined(&self) -> String {
        format!("{}\n{}", self.stdout, self.stderr)
    }

    fn assert_shows_no_text(&self, row: &str) {
        for text in [STRAY, LABEL] {
            assert!(!self.stdout.contains(text), "{row}: {}", self.stdout);
            assert!(!self.stderr.contains(text), "{row}: {}", self.stderr);
        }
    }
}

fn routectl(dir: &Path, args: &[&str]) -> Run {
    let out = Command::new(env!("CARGO_BIN_EXE_routectl"))
        .env("XDG_CONFIG_HOME", dir)
        .env("XDG_DATA_HOME", dir)
        .env("XDG_STATE_HOME", dir)
        .env("XDG_CACHE_HOME", dir)
        .env("HOME", dir)
        .env_remove("APPDATA")
        .env("NO_COLOR", "1")
        .env("ROUTECTL_LOG", "trace")
        .env_remove("RUST_LOG")
        .arg("--config")
        .arg(dir.join("config.toml"))
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .expect("spawn routectl binary");
    Run {
        code: out.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

/// A config with the entry `codex-one` holding `lines` and the given listener
/// tokens.
fn config(lines: &str, tokens: &str) -> String {
    format!(
        "version = {CURRENT}\n\
         [server]\nport = 1\n[server.auth]\ntokens = [{tokens}]\n\
         [providers.codex-one]\nformat = \"openai-responses\"\n\
         base_url = \"https://chatgpt.com/backend-api/codex\"\nauth = \"bearer\"\n{lines}\n\
         [models.m]\nprovider = \"codex-one\"\nupstream = \"gpt-5\"\n"
    )
}

/// (row, config text, the refusal up to [`UNKNOWN`])
fn refused_configs() -> Vec<(&'static str, String, &'static str)> {
    let stray = format!("oauth://{STRAY}#{LABEL}");
    vec![
        (
            "credential",
            config(&format!("credential = \"{stray}\""), ""),
            "provider `codex-one`: the login provider named in `credential`",
        ),
        (
            "account_id_ref",
            config(
                &format!("{GOOD_CREDENTIAL}\naccount_id_ref = \"{stray}\""),
                "",
            ),
            "provider `codex-one`: the login provider named in `account_id_ref`",
        ),
        (
            "listener token",
            config(GOOD_CREDENTIAL, &format!("\"{stray}\"")),
            "[server.auth].tokens entry #1: the login provider it names",
        ),
    ]
}

#[test]
fn every_config_command_refuses_the_config_and_leaves_the_file() {
    let commands: [&[&str]; 7] = [
        &["config", "check"],
        &["config", "show"],
        &["config", "show", "--effective"],
        &["config", "set", "retry.max_attempts", "2", "--yes"],
        &["config", "unset", "models.m", "--yes"],
        &[
            "provider",
            "add",
            "--name",
            "extra",
            "--format",
            "openai-chat",
            "--base-url",
            "http://127.0.0.1:1/api",
            "--secret-ref",
            "env://ROUTECTL_TEST_UNSET_KEY",
            "--yes",
        ],
        &["serve", "--port", "0"],
    ];
    for (setting, text, refusal) in refused_configs() {
        for command in commands {
            let row = format!("{setting}, {}", command[..2].join(" "));
            let tmp = tempfile::tempdir().unwrap();
            let path = tmp.path().join("config.toml");
            std::fs::write(&path, &text).unwrap();

            let run = routectl(tmp.path(), command);

            assert_eq!(run.code, 1, "{row}: {}", run.combined());
            let expected = format!("{refusal} {UNKNOWN}");
            assert_eq!(
                run.combined().matches(&expected).count(),
                1,
                "{row}: {}",
                run.combined()
            );
            run.assert_shows_no_text(&row);
            assert_eq!(std::fs::read_to_string(&path).unwrap(), text, "{row}");
        }
    }
}

/// An edit that would bring such a reference in is refused the same way.
#[test]
fn an_edit_that_names_an_unknown_login_provider_writes_nothing() {
    let stray = format!("oauth://{STRAY}#{LABEL}");
    let add = |reference| {
        vec![
            "provider",
            "add",
            "--name",
            "extra",
            "--format",
            "openai-chat",
            "--base-url",
            "http://127.0.0.1:1/api",
            "--yes",
            "--secret-ref",
            reference,
        ]
    };
    let set = |path, value| vec!["config", "set", path, value, "--yes"];
    let rows = [
        (
            "provider add",
            add(stray.as_str()),
            "provider `extra`: the login provider named in `credential`",
        ),
        (
            "config set credential",
            set("providers.codex-one.credential", stray.as_str()),
            "provider `codex-one`: the login provider named in `credential`",
        ),
        (
            "config set account_id_ref",
            set("providers.codex-one.account_id_ref", stray.as_str()),
            "provider `codex-one`: the login provider named in `account_id_ref`",
        ),
    ];
    let text = config(GOOD_CREDENTIAL, "");
    for (row, command, refusal) in rows {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.toml");
        std::fs::write(&path, &text).unwrap();

        let run = routectl(tmp.path(), &command);

        assert_eq!(run.code, 1, "{row}: {}", run.combined());
        assert!(
            run.stderr.contains(&format!("{refusal} {UNKNOWN}")),
            "{row}: {}",
            run.stderr
        );
        run.assert_shows_no_text(row);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text, "{row}");
    }
}

/// Every such token is one line of `config check`, by its position; a token
/// that is unusable for another reason keeps its own line.
#[test]
fn config_check_names_each_listener_token_once() {
    let stray = format!("\"oauth://{STRAY}\"");
    let unknown = |n| format!("[server.auth].tokens entry #{n}: the login provider it names");
    let rows = [
        (
            "two unknown logins",
            format!("{stray}, {stray}"),
            [unknown(1), unknown(2)],
        ),
        (
            "an unset variable first",
            format!("\"env://ROUTECTL_TEST_UNSET_KEY\", {stray}"),
            [
                "[server.auth].tokens entry #1: cannot resolve secret-ref".to_string(),
                unknown(2),
            ],
        ),
    ];
    for (row, tokens, expected) in rows {
        let tmp = tempfile::tempdir().unwrap();
        let text = config(GOOD_CREDENTIAL, &tokens);
        std::fs::write(tmp.path().join("config.toml"), text).unwrap();

        let run = routectl(tmp.path(), &["config", "check"]);

        let lines: Vec<&str> = run
            .stdout
            .lines()
            .filter(|l| l.contains("[server.auth].tokens entry"))
            .collect();
        assert_eq!(lines.len(), expected.len(), "{row}: {}", run.stdout);
        for line in &expected {
            assert!(run.stdout.contains(line), "{row}: {}", run.stdout);
        }
        run.assert_shows_no_text(row);
    }
}

/// `doctor` and `provider probe` read a config that does not validate. Doctor
/// gives the refusal once; both ask for the correction without the text.
#[test]
fn doctor_and_probe_name_the_entry_and_not_the_text() {
    let doctor: &[&str] = &["doctor"];
    let probe: &[&str] = &["provider", "probe"];
    for (setting, text, refusal) in refused_configs() {
        for command in [doctor, probe] {
            let row = format!("{setting}, {}", command.join(" "));
            let tmp = tempfile::tempdir().unwrap();
            std::fs::write(tmp.path().join("config.toml"), &text).unwrap();

            let run = routectl(tmp.path(), command);

            run.assert_shows_no_text(&row);
            if command == doctor {
                assert_eq!(
                    run.stdout.matches(&format!("{refusal} {UNKNOWN}")).count(),
                    1,
                    "{row}: {}",
                    run.stdout
                );
            } else {
                assert!(run.stdout.contains("codex-one"), "{row}: {}", run.stdout);
            }
        }
    }
}
