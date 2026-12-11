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
use crate::commands::login_surface::{SurfaceOutcome, surface};

/// A minimal config at the version this build writes.
fn base() -> String {
    format!(
        "version = {CURRENT_CONFIG_VERSION}\n\
         [server]\n\
         host = \"127.0.0.1\"\n\
         port = 8787\n"
    )
}

/// A hand-written Anthropic subscription entry named `name` whose
/// credential is `credential`.
fn anthropic_entry(name: &str, credential: &str) -> String {
    format!(
        "\n[providers.{name}]\n\
         format = \"anthropic-messages\"\n\
         base_url = \"https://api.anthropic.com\"\n\
         credential = \"{credential}\"\n\
         auth = \"bearer\"\n"
    )
}

/// A hand-written Codex subscription entry named `name` whose credential is
/// `credential` and whose account id comes from `account_id_ref`.
fn codex_entry(name: &str, credential: &str, account_id_ref: Option<&str>) -> String {
    let account_id = account_id_ref
        .map(|r| format!("account_id_ref = \"{r}\"\n"))
        .unwrap_or_default();
    format!(
        "\n[providers.{name}]\n\
         format = \"openai-responses\"\n\
         base_url = \"https://chatgpt.com/backend-api/codex\"\n\
         credential = \"{credential}\"\n\
         auth = \"bearer\"\n\
         {account_id}"
    )
}

/// A growth pool `name` holding `member`.
fn growth_pool(name: &str, member: &str) -> String {
    format!(
        "\n[pools.{name}]\n\
         members = [\"{member}\"]\n\
         accepts_new_logins = true\n"
    )
}

/// `base()` plus a hand-written entry whose oauth reference names the
/// anthropic seat `label`, already in a growth pool, so a login of that seat
/// has nothing to write.
fn base_with_anthropic_seat(label: &str) -> String {
    format!(
        "{}{}{}",
        base(),
        anthropic_entry("anthropic-mine", &format!("oauth://anthropic#{label}")),
        growth_pool("anthropic", "anthropic-mine")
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

/// Store a made-up `provider` seat under `label` where a real login would.
fn store_fake_seat(credentials: &Path, provider: &str, label: Option<&str>) {
    let seat = routectl_auth::oauth::types::seat_key(provider, label);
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

/// Run `routectl login anthropic --label <label>`; see [`login_as`].
async fn login(
    folder: &Folder,
    label: &str,
    surface: ConfigSurface<'_>,
) -> (routectl_core::Result<()>, Vec<Option<String>>) {
    login_as(folder, "anthropic", label, surface).await
}

/// Run `routectl login <provider> --label <label>` against `folder`'s config
/// with `--yes`, through a login step that records each label it was asked
/// to log in and stores a fake seat. Returns the result and those labels.
async fn login_as(
    folder: &Folder,
    provider: &str,
    label: &str,
    surface: ConfigSurface<'_>,
) -> (routectl_core::Result<()>, Vec<Option<String>>) {
    let calls = Mutex::new(Vec::new());
    let stub = async |opts: LoginOptions| -> Result<(), OAuthError> {
        store_fake_seat(&folder.credentials, provider, opts.label.as_deref());
        calls.lock().expect("calls lock").push(opts.label);
        Ok(())
    };
    let result = run_with(provider, false, None, Some(label), surface, stub).await;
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
     entry's `oauth://anthropic` reference already names is accepted as written)";

const RESERVED: &str = "--label `default` cannot be used: it is reserved for the unlabeled \
     seat. Nothing was stored and no login was started. Run the same `routectl login \
     anthropic` command again with another label";

const UNSHOWABLE: &str = "the --label value, which holds a character that cannot be shown, \
     cannot be used: a new provider entry is named after its label, and only ASCII letters, \
     digits, `-` and `_` are usable in that name. Nothing was stored and no login was \
     started. Run the same `routectl login anthropic` command again with a label made only \
     of those characters (a label that a provider entry's `oauth://anthropic` reference \
     already names is accepted as written)";

const BACKTICK: &str = "the --label value, which holds a backtick, cannot be used: a new \
     provider entry is named after its label, and only ASCII letters, digits, `-` and `_` are \
     usable in that name. Nothing was stored and no login was started. Run the same `routectl \
     login anthropic` command again with a label made only of those characters (a label that \
     a provider entry's `oauth://anthropic` reference already names is accepted as written)";

/// A label the config step would refuse for its name fails before the login
/// step: nothing is stored, the config is untouched, and the message states
/// the rule without echoing a hidden character.
///
/// The `other vendor` row: an entry naming the label under another
/// provider's reference does not name this provider's seat, so the label is
/// still checked, and the message's exemption is scoped to this provider.
#[tokio::test]
#[serial_test::serial]
async fn a_label_the_config_step_refuses_fails_before_any_login() {
    let other_vendor = format!(
        "{}{}{}",
        base(),
        codex_entry("codex-mine", "oauth://codex#my seat", None),
        growth_pool("codex", "codex-mine")
    );
    let rows = [
        ("space", base(), "my seat", CHARACTER_RULE),
        ("other vendor", other_vendor, "my seat", CHARACTER_RULE),
        ("reserved", base(), "default", RESERVED),
        ("escape", base(), "wo\u{1b}[2Jrk", UNSHOWABLE),
        ("control", base(), "my\u{7}seat", UNSHOWABLE),
        ("backtick", base(), "my`seat", BACKTICK),
    ];
    for (row, body, label, expected) in rows {
        // Arrange
        let folder = folder(Some(&body));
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

/// A label an existing entry already names by this provider's oauth
/// reference, in `credential` or in a Codex entry's `account_id_ref`, is
/// matched by that reference, so the login runs and the config is left as
/// it was. The `reserved` row is the label `default`, which is refused only
/// when no entry names `oauth://anthropic#default`. The `account_id_ref`
/// entry is in no pool (a pool member authenticates through `oauth://`), so
/// the config step offers to create one and the gate rejects that.
#[tokio::test]
#[serial_test::serial]
async fn a_label_an_existing_entry_names_still_logs_in() {
    let account_id_ref = format!(
        "{}{}",
        base(),
        codex_entry(
            "codex-mine",
            "env://CODEX_JWT",
            Some("oauth://codex#my seat")
        ),
    );
    let rows = [
        (
            "credential",
            "anthropic",
            base_with_anthropic_seat("my seat"),
            "my seat",
            SurfaceOutcome::Nothing,
        ),
        (
            "account_id_ref",
            "codex",
            account_id_ref,
            "my seat",
            SurfaceOutcome::Rejected,
        ),
        (
            "reserved",
            "anthropic",
            base_with_anthropic_seat("default"),
            "default",
            SurfaceOutcome::Nothing,
        ),
    ];
    for (row, provider, body, label, planned) in rows {
        // Arrange
        let folder = folder(Some(&body));
        let before = std::fs::read(&folder.config).expect("read config");

        // Act
        let (result, calls) = login_as(&folder, provider, label, auto(&folder.config)).await;

        // Assert
        result.unwrap_or_else(|e| panic!("row `{row}`: {e}"));
        assert_eq!(calls, [Some(label.to_string())], "row `{row}`");
        assert!(
            folder.credentials.exists(),
            "row `{row}`: the seat was stored"
        );
        assert_eq!(
            std::fs::read(&folder.config).expect("read config"),
            before,
            "row `{row}`: the entry already routes the seat, so nothing was written"
        );
        assert_eq!(
            surface(&folder.config, provider, Some(label), true).expect("surface"),
            planned,
            "row `{row}`: the config step planned against the file and matched the entry"
        );
    }
}

/// Two entries naming the seat make the config step ambiguous, which is a
/// refusal that depends on the rest of the config, not on the label: the
/// login runs, the seat is stored, and the later config step writes nothing.
#[tokio::test]
#[serial_test::serial]
async fn a_label_two_entries_name_logs_in_and_writes_nothing() {
    // Arrange
    let body = format!(
        "{}{}{}",
        base(),
        anthropic_entry("anthropic-one", "oauth://anthropic#my seat"),
        anthropic_entry("anthropic-two", "oauth://anthropic#my seat")
    );
    let folder = folder(Some(&body));
    let before = std::fs::read(&folder.config).expect("read config");

    // Act
    let (result, calls) = login(&folder, "my seat", auto(&folder.config)).await;

    // Assert
    result.expect("an ambiguous config does not fail the login");
    assert_eq!(calls, [Some("my seat".to_string())]);
    assert!(folder.credentials.exists(), "the seat was stored");
    assert_eq!(
        std::fs::read(&folder.config).expect("read config"),
        before,
        "two entries carry the seat, so nothing was written"
    );
    assert_eq!(
        surface(&folder.config, "anthropic", Some("my seat"), true).expect("surface"),
        SurfaceOutcome::Refused,
        "the config step refuses the seat as ambiguous"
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

/// A config file the config step would skip rather than plan against (not
/// UTF-8, refused by the preflight, unparseable, or parsed but invalid)
/// refuses no label: the login runs, the seat is stored, and the file is
/// left as it was.
#[tokio::test]
#[serial_test::serial]
async fn a_label_is_not_refused_against_a_config_the_config_step_skips() {
    let invalid = format!(
        "{}[models.ghost]\n\
         provider = \"nobody\"\n\
         upstream = \"x\"\n",
        base()
    );
    let unsupported_version = base().replacen(
        &format!("version = {CURRENT_CONFIG_VERSION}"),
        &format!("version = {}", CURRENT_CONFIG_VERSION + 1),
        1,
    );
    let mut not_utf8 = base().into_bytes();
    not_utf8.extend_from_slice(b"# \xff\n");
    let rows = [
        ("not UTF-8", not_utf8),
        ("unsupported version", unsupported_version.into_bytes()),
        ("unparseable", b"version = = [\n".to_vec()),
        ("invalid", invalid.into_bytes()),
    ];
    for (row, body) in rows {
        // Arrange
        let folder = folder(None);
        std::fs::write(&folder.config, &body).expect("write fixture config");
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
