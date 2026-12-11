//! Loaded via `#[cfg(test)] #[path = "login_label_tests.rs"] mod
//! label_tests;` in `login.rs`.
//!
//! Whether `routectl login --label` refuses a label before the login step,
//! over real temp config files. The login step is a recording stub that
//! stores a made-up seat where the real one would, so "nothing was stored"
//! and "the login ran" are both observable without a browser.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use routectl_auth::{LoginOptions, OAuthError};
use routectl_router::CURRENT_CONFIG_VERSION;
use routectl_testkit::ScopedEnv;

use super::{ConfigSurface, run_with};

/// A minimal config at the version this build writes.
fn base() -> String {
    format!(
        "version = {CURRENT_CONFIG_VERSION}\n\
         [server]\n\
         host = \"127.0.0.1\"\n\
         port = 8787\n"
    )
}

/// `base()` plus a hand-written entry whose oauth reference names the seat
/// `my seat`, already in a growth pool, so a login of that seat has nothing
/// to write.
fn base_with_spaced_seat() -> String {
    format!(
        "{}\n\
         [providers.anthropic-mine]\n\
         format = \"anthropic-messages\"\n\
         base_url = \"https://api.anthropic.com\"\n\
         credential = \"oauth://anthropic#my seat\"\n\
         auth = \"bearer\"\n\
         \n\
         [pools.anthropic]\n\
         members = [\"anthropic-mine\"]\n\
         accepts_new_logins = true\n",
        base()
    )
}

/// A temp config folder the default credential store resolves into.
struct Folder {
    _dir: tempfile::TempDir,
    _env: [ScopedEnv; 2],
    config: PathBuf,
    credentials: PathBuf,
}

/// Point the default config folder at a fresh temp dir, writing `body` as
/// its `config.toml` when given. Callers run under `#[serial_test::serial]`.
fn folder(body: Option<&str>) -> Folder {
    let dir = tempfile::tempdir().expect("tempdir");
    let env = [
        ScopedEnv::set("XDG_CONFIG_HOME", dir.path()),
        ScopedEnv::unset("ROUTECTL_CONFIG"),
    ];
    let root = routectl_core::config_dir::config_dir().expect("an absolute XDG_CONFIG_HOME");
    std::fs::create_dir_all(&root).expect("mkdir config folder");
    let config = root.join("config.toml");
    if let Some(body) = body {
        std::fs::write(&config, body).expect("write fixture config");
    }
    Folder {
        _dir: dir,
        _env: env,
        credentials: root.join("credentials.json"),
        config,
    }
}

/// Store a made-up seat under `label` where a real login would.
fn store_fake_seat(credentials: &Path, label: Option<&str>) {
    let seat = routectl_auth::oauth::types::seat_key("anthropic", label);
    let doc = serde_json::json!({
        "schema_version": 1,
        "providers": {
            seat: {
                "access_token": "fake-access-token",
                "refresh_token": "fake-refresh-token",
                "token_type": "Bearer",
                "expires_at_unix": 4_102_444_800_u64,
                "scopes": ["user:inference"],
                "account": { "email": null, "account_id": null },
                "obtained_at_unix": 0
            }
        }
    });
    std::fs::write(credentials, serde_json::to_vec_pretty(&doc).expect("json"))
        .expect("write credentials");
}

/// Run `routectl login anthropic --label <label>` against `folder`'s config
/// with `--yes`, through a login step that records each label it was asked
/// to log in and stores a fake seat. Returns the result and those labels.
async fn login(
    folder: &Folder,
    label: &str,
    surface: ConfigSurface<'_>,
) -> (routectl_core::Result<()>, Vec<Option<String>>) {
    let calls = Mutex::new(Vec::new());
    let stub = async |opts: LoginOptions| -> Result<(), OAuthError> {
        store_fake_seat(&folder.credentials, opts.label.as_deref());
        calls.lock().expect("calls lock").push(opts.label);
        Ok(())
    };
    let result = run_with("anthropic", false, None, Some(label), surface, stub).await;
    (result, calls.into_inner().expect("calls lock"))
}

fn auto(config: &Path) -> ConfigSurface<'_> {
    ConfigSurface::Auto {
        config_path: config,
        yes: true,
    }
}

const CHARACTER_RULE: &str = "--label `my seat` cannot be used: a new provider entry is named \
     after its label, and only ASCII letters, digits, `-` and `_` are usable in that name. \
     Nothing was stored and no login was started. Run the same `routectl login anthropic` \
     command again with a label made only of those characters (a label that a provider \
     entry's oauth:// reference already names is accepted as written)";

const RESERVED: &str = "--label `default` cannot be used: it is reserved for the unlabeled \
     seat. Nothing was stored and no login was started. Run the same `routectl login \
     anthropic` command again with another label";

const UNSHOWABLE: &str = "the --label value, which holds a character that cannot be shown, \
     cannot be used: a new provider entry is named after its label, and only ASCII letters, \
     digits, `-` and `_` are usable in that name. Nothing was stored and no login was \
     started. Run the same `routectl login anthropic` command again with a label made only \
     of those characters (a label that a provider entry's oauth:// reference already names \
     is accepted as written)";

const BACKTICK: &str = "the --label value, which holds a backtick, cannot be used: a new \
     provider entry is named after its label, and only ASCII letters, digits, `-` and `_` are \
     usable in that name. Nothing was stored and no login was started. Run the same `routectl \
     login anthropic` command again with a label made only of those characters (a label that \
     a provider entry's oauth:// reference already names is accepted as written)";

/// A label the config step would refuse for its name fails before the login
/// step: nothing is stored, the config is untouched, and the message states
/// the rule without echoing a hidden character.
#[tokio::test]
#[serial_test::serial]
async fn a_label_the_config_step_refuses_fails_before_any_login() {
    let rows = [
        ("space", "my seat", CHARACTER_RULE),
        ("reserved", "default", RESERVED),
        ("escape", "wo\u{1b}[2Jrk", UNSHOWABLE),
        ("control", "my\u{7}seat", UNSHOWABLE),
        ("backtick", "my`seat", BACKTICK),
    ];
    for (row, label, expected) in rows {
        // Arrange
        let folder = folder(Some(&base()));
        let before = std::fs::read(&folder.config).expect("read config");

        // Act
        let (result, calls) = login(&folder, label, auto(&folder.config)).await;

        // Assert
        let err = result.expect_err(row);
        assert_eq!(
            err.to_string(),
            format!("config: {expected}"),
            "row `{row}`"
        );
        assert!(calls.is_empty(), "row `{row}`: the login step ran");
        assert!(
            !folder.credentials.exists(),
            "row `{row}`: a credentials file was written"
        );
        assert_eq!(
            std::fs::read(&folder.config).expect("read config"),
            before,
            "row `{row}`: the config changed"
        );
    }
}

/// A label an existing entry already names by its oauth reference is
/// matched by that reference, so the login runs and the config step finds
/// nothing to write.
#[tokio::test]
#[serial_test::serial]
async fn a_label_an_existing_entry_names_still_logs_in() {
    // Arrange
    let folder = folder(Some(&base_with_spaced_seat()));
    let before = std::fs::read(&folder.config).expect("read config");

    // Act
    let (result, calls) = login(&folder, "my seat", auto(&folder.config)).await;

    // Assert
    result.expect("the login of an entry's own seat succeeds");
    assert_eq!(calls, [Some("my seat".to_string())]);
    assert!(folder.credentials.exists(), "the seat was stored");
    assert_eq!(
        std::fs::read(&folder.config).expect("read config"),
        before,
        "the entry already routes the seat, so nothing was written"
    );
}

/// The positive control: a usable label on a config with no entry for it
/// logs in, and the config step writes its entry.
#[tokio::test]
#[serial_test::serial]
async fn a_usable_label_logs_in_and_writes_its_entry() {
    // Arrange
    let folder = folder(Some(&base()));

    // Act
    let (result, calls) = login(&folder, "work", auto(&folder.config)).await;

    // Assert
    result.expect("a usable label logs in");
    assert_eq!(calls, [Some("work".to_string())]);
    let text = std::fs::read_to_string(&folder.config).expect("read config");
    assert!(text.contains("[providers.anthropic-work]"), "{text}");
}

/// Where the config step would not refuse the label (it never plans: no
/// config file, or a caller that writes no config), the login runs as it
/// did before.
#[tokio::test]
#[serial_test::serial]
async fn a_label_is_not_refused_where_the_config_step_would_not_refuse_it() {
    for (row, label) in [("space", "my seat"), ("reserved", "default")] {
        for has_config in [false, true] {
            // Arrange
            let folder = folder(has_config.then(base).as_deref());
            let surface = if has_config {
                ConfigSurface::Skip { rerun: None }
            } else {
                auto(&folder.config)
            };
            let at = format!("row `{row}`, config file {has_config}");

            // Act
            let (result, calls) = login(&folder, label, surface).await;

            // Assert
            result.unwrap_or_else(|e| panic!("{at}: {e}"));
            assert_eq!(calls, [Some(label.to_string())], "{at}");
            assert!(folder.credentials.exists(), "{at}: the seat was stored");
            assert_eq!(folder.config.exists(), has_config, "{at}");
        }
    }
}

/// A config file the config step would skip rather than plan against (one
/// that does not parse, or one that parses but fails validation) refuses no
/// label: the login runs, the seat is stored, and the file is left as it was.
#[tokio::test]
#[serial_test::serial]
async fn a_label_is_not_refused_against_a_config_the_config_step_skips() {
    let invalid = format!(
        "{}[models.ghost]\n\
         provider = \"nobody\"\n\
         upstream = \"x\"\n",
        base()
    );
    let rows = [
        ("unparseable", "version = = [\n".to_string()),
        ("invalid", invalid),
    ];
    for (row, body) in rows {
        // Arrange
        let folder = folder(Some(&body));
        let before = std::fs::read(&folder.config).expect("read config");

        // Act
        let (result, calls) = login(&folder, "my seat", auto(&folder.config)).await;

        // Assert
        result.unwrap_or_else(|e| panic!("row `{row}`: {e}"));
        assert_eq!(calls, [Some("my seat".to_string())], "row `{row}`");
        assert!(
            folder.credentials.exists(),
            "row `{row}`: the seat was stored"
        );
        assert_eq!(
            std::fs::read(&folder.config).expect("read config"),
            before,
            "row `{row}`: the config changed"
        );
    }
}
