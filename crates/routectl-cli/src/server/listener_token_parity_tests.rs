//! `config check` refuses exactly the `[server.auth].tokens` lists startup
//! refuses, at the same entry, over one table of sources. The env rows run
//! in a child process whose environment is built at spawn.

use routectl_core::Error;
use routectl_router::{Config, ServerAuth, ServerConfig};

use super::resolve_listener_tokens;
use crate::commands::config::listener_token_error;

const VALID: &str = "ROUTECTL_TEST_PARITY_VALID";
const EMPTY: &str = "ROUTECTL_TEST_PARITY_EMPTY";
const BLANK: &str = "ROUTECTL_TEST_PARITY_BLANK";
const UNSET: &str = "ROUTECTL_TEST_PARITY_UNSET";
/// The refusal both surfaces give a source that resolves to a blank value.
const EMPTY_REASON: &str = "resolved to an empty token";

fn with_tokens(tokens: Option<Vec<String>>) -> Config {
    Config {
        server: ServerConfig {
            auth: tokens.map(|tokens| ServerAuth { tokens }),
            ..ServerConfig::default()
        },
        ..Config::default()
    }
}

fn token_file(dir: &std::path::Path, name: &str, contents: &str) -> String {
    let path = dir.join(name);
    std::fs::write(&path, contents).expect("write token file");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("chmod 600");
    }
    format!("file://{}", path.display())
}

fn env(name: &str) -> String {
    format!("env://{name}")
}

/// (row, tokens, entry startup refuses or `None` when it accepts)
type Row = (&'static str, Option<Vec<String>>, Option<usize>);

fn rows(dir: &std::path::Path) -> Vec<Row> {
    let file = |name, contents| token_file(dir, name, contents);
    let missing = format!("file://{}", dir.join("absent").display());
    let not_utf8 = file("binary", "tok");
    std::fs::write(dir.join("binary"), [0xff, 0xfe]).expect("write non-utf8 token");
    vec![
        ("auth block absent", None, None),
        ("empty token list", Some(vec![]), None),
        ("valid env", Some(vec![env(VALID)]), None),
        ("valid file", Some(vec![file("ok", "tok\n")]), None),
        (
            "valid env and file",
            Some(vec![env(VALID), file("ok2", "t")]),
            None,
        ),
        ("unset env", Some(vec![env(UNSET)]), Some(1)),
        ("empty env", Some(vec![env(EMPTY)]), Some(1)),
        ("blank env", Some(vec![env(BLANK)]), Some(1)),
        ("empty file", Some(vec![file("empty", "")]), Some(1)),
        ("blank file", Some(vec![file("blank", "  \n")]), Some(1)),
        ("missing file", Some(vec![missing]), Some(1)),
        (
            "directory",
            Some(vec![format!("file://{}", dir.display())]),
            Some(1),
        ),
        ("not utf8", Some(vec![not_utf8]), Some(1)),
        ("env without name", Some(vec!["env://".into()]), Some(1)),
        (
            "relative file",
            Some(vec!["file://rel/tok".into()]),
            Some(1),
        ),
        ("no scheme", Some(vec!["bare-value".into()]), Some(1)),
        ("literal", Some(vec!["literal:inline".into()]), Some(1)),
        ("oauth", Some(vec!["oauth://anthropic".into()]), Some(1)),
        ("later entry", Some(vec![env(VALID), env(UNSET)]), Some(2)),
        ("first of two", Some(vec![env(UNSET), env(VALID)]), Some(1)),
        #[cfg(unix)]
        (
            "permissive file",
            Some(vec![permissive_token_file(dir)]),
            Some(1),
        ),
    ]
}

/// A token file startup refuses only for its mode: group and other readable.
#[cfg(unix)]
fn permissive_token_file(dir: &std::path::Path) -> String {
    use std::os::unix::fs::PermissionsExt;
    let uri = token_file(dir, "permissive", "tok");
    let open = std::fs::Permissions::from_mode(0o644);
    std::fs::set_permissions(dir.join("permissive"), open).expect("chmod 644");
    uri
}

#[test]
fn config_check_refuses_the_listener_tokens_startup_refuses() {
    let extra = [
        (VALID, "tok".to_string()),
        (EMPTY, String::new()),
        (BLANK, " \t ".to_string()),
    ];
    crate::test_child::in_child(
        module_path!(),
        "config_check_refuses_the_listener_tokens_startup_refuses",
        &extra,
        |home| {
            crate::test_child::current_thread(async {
                for (row, tokens, refused) in rows(home) {
                    let config = with_tokens(tokens);

                    let startup = resolve_listener_tokens(&config).await;
                    let check = listener_token_error(&config).await;

                    let marker = refused.map(|n| format!("[server.auth].tokens entry #{n}: "));
                    match (&startup, &marker) {
                        (Ok(_), None) => {}
                        (Err(Error::Config(msg)), Some(m)) => {
                            assert!(msg.starts_with(m.as_str()), "{row}: startup {msg}");
                        }
                        (other, _) => panic!("{row}: startup {other:?}"),
                    }
                    match (&check, &marker) {
                        (None, None) => {}
                        (Some(line), Some(m)) => {
                            assert!(line.starts_with(m.as_str()), "{row}: check {line}");
                        }
                        (other, _) => panic!("{row}: check {other:?}"),
                    }
                    let startup_empty = startup
                        .as_ref()
                        .is_err_and(|e| e.to_string().contains(EMPTY_REASON));
                    let check_empty = check.as_ref().is_some_and(|l| l.contains(EMPTY_REASON));
                    assert_eq!(
                        check_empty, startup_empty,
                        "{row}: empty-token kind differs"
                    );
                }
            });
        },
    );
}

/// Startup's refusal text for an unset variable is unchanged: it still
/// carries the store's own cause.
#[test]
fn startup_refusal_keeps_the_store_cause() {
    crate::test_child::in_child(
        module_path!(),
        "startup_refusal_keeps_the_store_cause",
        &[],
        |_| {
            crate::test_child::current_thread(async {
                let config = with_tokens(Some(vec![env(UNSET)]));

                let err = resolve_listener_tokens(&config).await.expect_err("unset");

                assert_eq!(
                    err.to_string(),
                    format!("config: [server.auth].tokens entry #1: auth: env var {UNSET} not set")
                );
            });
        },
    );
}
