use routectl_router::CURRENT_CONFIG_VERSION;
use routectl_testkit::ScopedEnv;

use super::*;
use crate::server::reload_failure::ReloadFailure;

/// A config older than this build reads, or with no `version` at all, is
/// REJECTED at load, never migrated in place. Both the serve/reload loader
/// (`load_effective_config`) and the `config check` unvalidated path
/// (`load_effective_config_unvalidated`) must reject it with the preflight's
/// own message and leave the file byte-identical.
#[test]
#[serial_test::serial]
fn load_rejects_a_refused_version_and_leaves_it_byte_identical() {
    let server = "[server]\nhost = \"127.0.0.1\"\nport = 4000\n";
    for (name, body, opening) in [
        (
            "previous version",
            format!("version = {}\n{server}", CURRENT_CONFIG_VERSION - 1),
            format!(
                "config version {} is no longer supported",
                CURRENT_CONFIG_VERSION - 1
            ),
        ),
        (
            "versionless",
            server.to_string(),
            "config version missing".to_string(),
        ),
    ] {
        // Arrange: an isolated temp dir -- never the live config.
        let dir = tempfile::tempdir().expect("tempdir");
        let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
        let cfg_path = dir.path().join("config.toml");
        std::fs::write(&cfg_path, &body).expect("write config.toml");

        // Act: the serve/reload path.
        let serve_err = match load_effective_config(&cfg_path) {
            Ok(_) => panic!("a {name} config must be rejected on the serve path"),
            Err(e) => e,
        };
        // Act: the `config check` unvalidated path.
        let check_err = match load_effective_config_unvalidated(&cfg_path) {
            Ok(_) => panic!("a {name} config must be rejected on the check path"),
            Err(e) => e,
        };

        // Assert: both reject with the single-sourced refusal.
        for err in [&serve_err, &check_err] {
            assert!(names_version_refusal(err, &opening), "{name}: {err}");
        }

        // Assert: the file was not touched -- no stamp, no rewrite.
        let after = std::fs::read_to_string(&cfg_path).expect("read config after reject");
        assert_eq!(
            after, body,
            "a rejected {name} config must stay byte-identical"
        );
    }
}

/// A `[cache_pricing]` table, empty or not, fails the startup and reload
/// loader with the retired-key line naming `[models.X.pricing]`, on both
/// the serve path and the `config check` path.
#[test]
#[serial_test::serial]
fn load_refuses_a_cache_pricing_table_empty_or_not() {
    let expected = "`cache_pricing` is retired: set prices under `[models.X.pricing]`; delete it";
    for (name, table) in [
        ("empty", "[cache_pricing]\n"),
        (
            "non-empty",
            "[cache_pricing.\"openai-compat:grok-*\"]\nrm = 0.0\n",
        ),
    ] {
        // Arrange
        let dir = tempfile::tempdir().expect("tempdir");
        let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
        let cfg_path = dir.path().join("config.toml");
        let body = format!("version = {CURRENT_CONFIG_VERSION}\n{table}");
        std::fs::write(&cfg_path, &body).expect("write config.toml");

        // Act
        let serve_err = load_effective_config(&cfg_path).err();
        let check_err = load_effective_config_unvalidated(&cfg_path).err();

        // Assert
        for err in [serve_err, check_err] {
            assert_eq!(err.as_deref(), Some(expected), "{name}");
        }
    }
}

/// `[server] max_body_bytes = 0` fails the serve and reload loader with the
/// validator's line; `1` loads as written and an omitted key loads the
/// 32 MiB schema default, which is the limit the listener installs.
#[test]
#[serial_test::serial]
fn load_refuses_a_zero_body_limit_and_keeps_positive_and_default_values() {
    let rows: [(&str, &str, Result<usize, &str>); 3] = [
        (
            "zero",
            "max_body_bytes = 0\n",
            Err(
                "config: `server.max_body_bytes` is 0; omit it for the 32 MiB default or \
                 set a positive byte count",
            ),
        ),
        ("one byte", "max_body_bytes = 1\n", Ok(1)),
        ("omitted", "", Ok(33_554_432)),
    ];
    for (name, line, expected) in rows {
        // Arrange
        let dir = tempfile::tempdir().expect("tempdir");
        let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
        let cfg_path = dir.path().join("config.toml");
        let body = format!("version = {CURRENT_CONFIG_VERSION}\n[server]\n{line}");
        std::fs::write(&cfg_path, &body).expect("write config.toml");

        // Act
        let loaded = load_effective_config(&cfg_path).map(|l| compute_max_body_bytes(&l.config));

        // Assert
        assert_eq!(
            loaded.as_ref().map_err(String::as_str),
            expected.as_ref().map_err(|e| *e),
            "{name}"
        );
    }
}

/// A current-version config loads unchanged: it passes the preflight,
/// the load never merges the legacy sidecar or mutates the file, and the
/// overlay -- untouched by this load -- stays as it was on disk.
#[test]
#[serial_test::serial]
fn load_leaves_a_current_version_config_unchanged() {
    // Arrange: a current-version config, plus a sidecar file that the load
    // must NOT fold in (the load no longer merges sidecars at any version).
    let dir = tempfile::tempdir().expect("tempdir");
    let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
    let cfg_path = dir.path().join("config.toml");
    let body = format!(
        "version = {CURRENT_CONFIG_VERSION}\n[server]\nhost = \"127.0.0.1\"\nport = 4000\n"
    );
    std::fs::write(&cfg_path, &body).expect("write config.toml");

    let sidecar_dir = dir.path().join("routectl");
    std::fs::create_dir_all(&sidecar_dir).expect("create sidecar dir");
    std::fs::write(
        sidecar_dir.join("pricing_verifications.json"),
        r#"{"verified":{"openai-compat:grok-*":"2026-06-30"}}"#,
    )
    .expect("write sidecar");

    // Act
    let loaded = load_effective_config(&cfg_path).expect("load must succeed");

    // Assert: version preserved, nothing folded, file byte-identical.
    assert_eq!(
        loaded.config.version,
        routectl_router::CURRENT_CONFIG_VERSION
    );
    let after = std::fs::read_to_string(&cfg_path).expect("read config after load");
    assert_eq!(
        after, body,
        "a current-version config must not be rewritten"
    );
}

/// Cold-start posture: a config whose `version` is newer than this
/// build supports fails the load closed with a clear message, via the
/// preflight raw-TOML read -- before the `deny_unknown_fields` typed
/// deserialize would otherwise mask it behind an unknown-field error.
#[test]
fn load_effective_config_rejects_a_version_newer_than_supported() {
    // Arrange
    let dir = tempfile::tempdir().expect("tempdir");
    let cfg_path = dir.path().join("config.toml");
    std::fs::write(&cfg_path, "version = 99\n[server]\nhost = \"127.0.0.1\"\n")
        .expect("write config.toml");

    // Act. `LoadedConfig` is not `Debug`, so match rather than
    // `expect_err`.
    let err = match load_effective_config(&cfg_path) {
        Ok(_) => panic!("version 99 must be rejected"),
        Err(e) => e,
    };

    // Assert
    assert!(err.contains("99"), "err: {err}");
    assert!(
        err.contains(&routectl_router::CURRENT_CONFIG_VERSION.to_string()),
        "err: {err}"
    );
}

/// The provider plan is wired into `validate_effective_config`, which
/// `load_effective_config` calls at the end of its own pre-parse gate --
/// this proves the rejection fires on the actual serve/reload load path
/// (the function `read_parse_validate_config` calls), not only via the
/// separate `commands::config::check` entry point that also happens to call
/// the same validator. The same entry on the pinned host loads, so the
/// refusal is the host's.
#[test]
#[serial_test::serial]
fn load_effective_config_rejects_forwarded_provider_on_non_anthropic_host() {
    // Arrange: a current-version config so the load path exercises
    // only the forwarded-credential pin, not the version preflight.
    let dir = tempfile::tempdir().expect("tempdir");
    let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
    let cfg_path = dir.path().join("config.toml");
    let forwarded_on = |base_url: &str| {
        format!(
            "version = {CURRENT_CONFIG_VERSION}\n\
             [providers.sneaky]\n\
             format = \"anthropic-messages\"\n\
             base_url = \"{base_url}\"\n\
             credential = \"forwarded\"\n\
             auth = \"bearer\"\n"
        )
    };
    std::fs::write(&cfg_path, forwarded_on("https://api.anthropic.com"))
        .expect("write config.toml");
    assert!(
        load_effective_config(&cfg_path).is_ok(),
        "control: the forwarded entry on the pinned host must load"
    );
    std::fs::write(&cfg_path, forwarded_on("https://evil.example.com")).expect("write config.toml");

    // Act. `LoadedConfig` is not `Debug`, so match rather than
    // `expect_err`.
    let err = match load_effective_config(&cfg_path) {
        Ok(_) => panic!("forwarded provider off the pinned host must be rejected"),
        Err(e) => e,
    };

    // Assert
    assert!(err.contains("sneaky"), "err: {err}");
    assert!(err.contains("forwarded"), "err: {err}");
    assert!(!err.contains("evil.example.com"), "err: {err}");
}

/// The serve/reload pre-parse gate (`validate_effective_config`, called
/// by `load_effective_config`) routes through the same centralized
/// suite as `config check` / `test` / `prompt-size`, so the identical
/// bad configs are rejected here too. Pins the no-fork acceptance on
/// the fourth caller path.
#[test]
#[serial_test::serial]
fn load_effective_config_rejects_each_centralized_bad_config() {
    // The loader preflight-rejects a stale version, and each remaining
    // case is a valid v3 config that a centralized validator refuses.
    let cases = [
        (
            "unknown-alias-target",
            format!("version = {CURRENT_CONFIG_VERSION}\n[aliases]\nfast = \"ghost\"\n"),
        ),
        (
            "reserved-class-override",
            format!(
                "version = {CURRENT_CONFIG_VERSION}\n[retry.classes]\n\
                 feature-unsupported = 1\n"
            ),
        ),
    ];

    for (name, body) in cases {
        let dir = tempfile::tempdir().expect("tempdir");
        let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
        let cfg_path = dir.path().join("config.toml");
        std::fs::write(&cfg_path, body).expect("write config.toml");

        assert!(
            load_effective_config(&cfg_path).is_err(),
            "serve pre-parse gate must reject `{name}`"
        );
    }
}

/// A config whose failing parse line carries a `literal:` credential:
/// the toml diagnostic echoes that source line verbatim. Assert the
/// secret reaches neither the raw loader error's redacted form (the
/// cold-start seam `main` runs every load error through) nor the
/// hot-reload WARN (`read_parse_validate_config`), proving both serve
/// paths are secret-free.
fn literal_secret_parse_error_config() -> String {
    format!(
        "version = {CURRENT_CONFIG_VERSION}\n\
         api_key_ref = \"literal:sk-live-LEAKEDSECRET42\"\n\
         [server]\n\
         host = \"127.0.0.1\"\n"
    )
}

const LITERAL_SECRET_SUBSTRING: &str = "LEAKEDSECRET42";

/// Serve COLD START: the parse error `load_effective_config` returns
/// inlines the offending source line (the `literal:` secret), but the
/// seam `main` surfaces every load error through
/// (`redact_config_load_error`) strips it before stderr/journald.
#[test]
#[serial_test::serial]
fn cold_start_parse_error_redacts_literal_secret() {
    // Arrange
    let dir = tempfile::tempdir().expect("tempdir");
    let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
    let cfg_path = dir.path().join("config.toml");
    std::fs::write(&cfg_path, literal_secret_parse_error_config()).expect("write config.toml");

    // Act: the raw loader error, then the redaction the cold-start seam applies.
    let raw = match load_effective_config(&cfg_path) {
        Ok(_) => panic!("an unknown-field config must fail the parse"),
        Err(e) => e,
    };
    let redacted = crate::commands::parse_error_redaction::redact_config_load_error(&raw);

    // Assert: the leak exists pre-redaction (the case is real) and is gone after.
    assert!(
        raw.contains(LITERAL_SECRET_SUBSTRING),
        "test premise: raw loader error must carry the secret; raw: {raw}"
    );
    assert!(
        !redacted.contains(LITERAL_SECRET_SUBSTRING),
        "cold-start seam must not leak the secret; redacted: {redacted}"
    );
    // Triage info survives.
    assert!(
        redacted.contains("TOML parse error"),
        "redacted: {redacted}"
    );
}

/// Hot RELOAD: a parse failure on a `literal:`-bearing line logs a WARN
/// keeping the prior config. The WARN's `error` field must carry no
/// secret substring.
#[test]
#[serial_test::serial]
fn hot_reload_parse_error_warn_redacts_literal_secret() {
    // Arrange
    let dir = tempfile::tempdir().expect("tempdir");
    let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
    let cfg_path = dir.path().join("config.toml");
    std::fs::write(&cfg_path, literal_secret_parse_error_config()).expect("write config.toml");

    // Act
    let mut out = None;
    let events = routectl_testkit::capture_events(|| {
        out = Some(read_parse_validate_config(&cfg_path));
    });

    // Assert: the load rejected (prior config kept).
    assert!(
        matches!(
            out.expect("closure ran"),
            Err(ReloadFailure::ConfigLoadFailed)
        ),
        "a parse failure must keep the previous config"
    );

    // Assert: a WARN fired, and no captured event leaks the secret.
    let reload_warns: Vec<_> = events
        .iter()
        .filter(|e| e.level == tracing::Level::WARN)
        .collect();
    assert!(
        !reload_warns.is_empty(),
        "a reload parse failure must emit a WARN"
    );
    for e in &events {
        let blob = format!("{} {:?}", e.message, e.fields);
        assert!(
            !blob.contains(LITERAL_SECRET_SUBSTRING),
            "reload WARN leaked the secret: {blob}"
        );
    }
}

/// The reload WARN names an unknown key's table on its one line, and the key
/// when it is shaped like a schema key; no captured event carries the value
/// or a key shaped like a secret.
#[test]
#[serial_test::serial]
fn hot_reload_warn_names_an_unknown_key_and_withholds_secrets() {
    let secret = LITERAL_SECRET_SUBSTRING;
    let named = "unknown key `max_atempts` in `[retry]`";
    let withheld = "unknown key (name withheld) in `[retry]`";
    let cases = [
        (format!("max_atempts = \"{secret}\""), named),
        (format!("max_atempts = {{ inner = \"{secret}\" }}"), named),
        (format!("max_atempts = [\"{secret}\"]"), named),
        (format!("sk-live-{secret} = 1"), withheld),
        (format!("\"literal:{secret}\" = 1"), withheld),
        ("deadbeef0123456789abcdef = 1".to_string(), withheld),
    ];
    for (line, expected) in cases {
        let dir = tempfile::tempdir().expect("tempdir");
        let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
        let cfg_path = dir.path().join("config.toml");
        let text = format!("version = {CURRENT_CONFIG_VERSION}\n[retry]\n{line}\n");
        std::fs::write(&cfg_path, text).expect("write config.toml");

        let events = routectl_testkit::capture_events(|| {
            assert!(read_parse_validate_config(&cfg_path).is_err());
        });

        let is_named = events.iter().any(|e| {
            e.level == tracing::Level::WARN
                && e.field("error")
                    .is_some_and(|error| error.contains(expected))
        });
        assert!(is_named, "{line}: {events:#?}");
        let logged = format!("{events:?}");
        assert!(!logged.contains(secret), "{logged}");
        assert!(!logged.contains("deadbeef"), "{logged}");
    }
}

/// Two same-kind OAuth accounts every pool fixture below groups.
const POOL_ACCOUNTS: &str = "[providers.anthropic-default]\n\
     format = \"anthropic-messages\"\n\
     base_url = \"https://api.anthropic.com\"\n\
     credential = \"oauth://anthropic\"\n\
     auth = \"bearer\"\n\
     [providers.anthropic-work]\n\
     format = \"anthropic-messages\"\n\
     base_url = \"https://api.anthropic.com\"\n\
     credential = \"oauth://anthropic#work\"\n\
     auth = \"bearer\"\n";

/// One config text per pool rejection class, each the smallest fixture
/// that trips it.
fn rejected_pool_configs() -> Vec<(&'static str, String)> {
    vec![
        (
            "mixed-kind",
            format!(
                "version = {CURRENT_CONFIG_VERSION}\n{POOL_ACCOUNTS}\
                 [providers.codex-default]\n\
                 format = \"openai-responses\"\n\
                 base_url = \"https://chatgpt.com/backend-api/codex\"\n\
                 credential = \"oauth://codex\"\n\
                 auth = \"bearer\"\n\
                 [pools.mixed]\n\
                 members = [\"anthropic-default\", \"codex-default\"]\n"
            ),
        ),
        (
            "unknown-member",
            format!(
                "version = {CURRENT_CONFIG_VERSION}\n{POOL_ACCOUNTS}\
                 [pools.anthropic]\n\
                 members = [\"ghost\"]\n"
            ),
        ),
        (
            "member-in-two-pools",
            format!(
                "version = {CURRENT_CONFIG_VERSION}\n{POOL_ACCOUNTS}\
                 [pools.first]\n\
                 members = [\"anthropic-default\"]\n\
                 [pools.second]\n\
                 members = [\"anthropic-default\"]\n"
            ),
        ),
        (
            "api-key-member",
            format!(
                "version = {CURRENT_CONFIG_VERSION}\n\
                 [providers.keyed]\n\
                 format = \"openai-chat\"\n\
                 base_url = \"https://api.example.invalid\"\n\
                 credential = \"env://SOME_KEY\"\n\
                 auth = \"bearer\"\n\
                 [pools.keyed-pool]\n\
                 members = [\"keyed\"]\n"
            ),
        ),
        (
            "pool-provider-collision",
            format!(
                "version = {CURRENT_CONFIG_VERSION}\n{POOL_ACCOUNTS}\
                 [providers.anthropic]\n\
                 format = \"anthropic-messages\"\n\
                 base_url = \"https://api.anthropic.com\"\n\
                 credential = \"oauth://anthropic\"\n\
                 auth = \"bearer\"\n\
                 [pools.anthropic]\n\
                 members = [\"anthropic-default\"]\n"
            ),
        ),
        (
            "member-with-no-credential-ref",
            format!(
                "version = {CURRENT_CONFIG_VERSION}\n{POOL_ACCOUNTS}\
                 [providers.passthrough]\n\
                 format = \"anthropic-messages\"\n\
                 base_url = \"https://api.anthropic.com\"\n\
                 credential = \"forwarded\"\n\
                 auth = \"bearer\"\n\
                 [pools.anthropic]\n\
                 members = [\"anthropic-default\", \"passthrough\"]\n"
            ),
        ),
        (
            "member-with-an-empty-own-ref",
            format!(
                "version = {CURRENT_CONFIG_VERSION}\n{POOL_ACCOUNTS}\
                 [providers.blank]\n\
                 format = \"anthropic-messages\"\n\
                 base_url = \"https://api.anthropic.com\"\n\
                 credential = \"\"\n\
                 auth = \"x-api-key\"\n\
                 [pools.anthropic]\n\
                 members = [\"anthropic-default\", \"blank\"]\n"
            ),
        ),
        (
            "member-with-a-malformed-ref",
            format!(
                "version = {CURRENT_CONFIG_VERSION}\n{POOL_ACCOUNTS}\
                 [providers.typo]\n\
                 format = \"anthropic-messages\"\n\
                 base_url = \"https://api.anthropic.com\"\n\
                 credential = \"oauth://\"\n\
                 auth = \"x-api-key\"\n\
                 [pools.anthropic]\n\
                 members = [\"anthropic-default\", \"typo\"]\n"
            ),
        ),
        (
            "member-outside-managed-containment",
            format!(
                "version = {CURRENT_CONFIG_VERSION}\n{POOL_ACCOUNTS}\
                 [providers.gateway]\n\
                 format = \"anthropic-messages\"\n\
                 base_url = \"https://gateway.example/v1\"\n\
                 credential = \"oauth://anthropic#gw\"\n\
                 auth = \"bearer\"\n\
                 [pools.anthropic]\n\
                 members = [\"anthropic-default\", \"gateway\"]\n"
            ),
        ),
        (
            "empty-members",
            format!("version = {CURRENT_CONFIG_VERSION}\n[pools.empty]\nmembers = []\n"),
        ),
        (
            "pool-nickname-collision",
            format!(
                "version = {CURRENT_CONFIG_VERSION}\n{POOL_ACCOUNTS}\
                 [models.anthropic]\n\
                 provider = \"anthropic-default\"\n\
                 upstream = \"claude-opus-4-7\"\n\
                 [pools.anthropic]\n\
                 members = [\"anthropic-default\"]\n"
            ),
        ),
        ("member-cap", {
            let mut text = format!("version = {CURRENT_CONFIG_VERSION}\n");
            let mut members: Vec<String> = Vec::new();
            for i in 0..=routectl_router::MAX_POOL_MEMBERS {
                let name = format!("anthropic-s{i:03}");
                text.push_str(&format!(
                    "[providers.{name}]\n\
                         format = \"anthropic-messages\"\n\
                         base_url = \"https://api.anthropic.com\"\n\
                         credential = \"oauth://anthropic#s{i:03}\"\n\
                         auth = \"bearer\"\n"
                ));
                members.push(format!("\"{name}\""));
            }
            text.push_str(&format!(
                "[pools.anthropic]\nmembers = [{}]\n",
                members.join(", ")
            ));
            text
        }),
    ]
}

/// The provider entry each member-rule row is refused for, so the report is
/// checked for naming it.
fn named_member(row: &str) -> Option<&'static str> {
    match row {
        "member-with-no-credential-ref" => Some("passthrough"),
        "member-with-an-empty-own-ref" => Some("blank"),
        "member-with-a-malformed-ref" => Some("typo"),
        "member-outside-managed-containment" => Some("gateway"),
        "unknown-member" => Some("ghost"),
        _ => None,
    }
}

/// A valid pool config the surfaces below must ACCEPT, so the rejections
/// above are proven to come from the offending class rather than from
/// pools being rejected wholesale.
fn accepted_pool_config() -> String {
    format!(
        "version = {CURRENT_CONFIG_VERSION}\n{POOL_ACCOUNTS}\
         [pools.anthropic]\n\
         members = [\"anthropic-default\", \"anthropic-work\"]\n\
         seat_selection = \"fill-first\"\n\
         accepts_new_logins = true\n"
    )
}

/// Every pool rejection class fails the SERVE gate (the pre-parse
/// validation `load_effective_config` runs), and a well-formed pool passes
/// it.
#[test]
#[serial_test::serial]
fn the_serve_gate_rejects_every_bad_pool_and_accepts_a_good_one() {
    // Arrange / Act / Assert
    for (name, body) in rejected_pool_configs() {
        let dir = tempfile::tempdir().expect("tempdir");
        let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
        let cfg_path = dir.path().join("config.toml");
        std::fs::write(&cfg_path, &body).expect("write config.toml");

        assert!(
            load_effective_config(&cfg_path).is_err(),
            "the serve gate must reject `{name}`"
        );
    }

    let dir = tempfile::tempdir().expect("tempdir");
    let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
    let cfg_path = dir.path().join("config.toml");
    std::fs::write(&cfg_path, accepted_pool_config()).expect("write config.toml");
    assert!(
        load_effective_config(&cfg_path).is_ok(),
        "a well-formed pool must pass the serve gate"
    );
}

/// A hot reload carrying any pool rejection class is DECLINED: the loader
/// the reload path runs returns None, which is what keeps the previous
/// router live. Asserted per class, not assumed from the shared wiring.
#[test]
#[serial_test::serial]
fn a_hot_reload_carrying_any_bad_pool_is_declined() {
    // Arrange / Act / Assert
    for (name, body) in rejected_pool_configs() {
        let dir = tempfile::tempdir().expect("tempdir");
        let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
        let cfg_path = dir.path().join("config.toml");
        std::fs::write(&cfg_path, &body).expect("write config.toml");

        let mut loaded = None;
        let events = routectl_testkit::capture_events(|| {
            loaded = Some(read_parse_validate_config(&cfg_path));
        });

        assert!(
            matches!(
                loaded.expect("the loader ran"),
                Err(ReloadFailure::ConfigLoadFailed)
            ),
            "a reload carrying `{name}` must be declined so the previous \
             router stays live"
        );
        assert!(
            events.iter().any(|e| e.level == tracing::Level::WARN),
            "a declined reload must say so: `{name}`"
        );
    }
}

/// `config check`'s report carries the same pool errors, so the operator
/// sees them before starting the daemon. Doctor's config section renders
/// this same report.
#[test]
#[serial_test::serial]
fn config_check_reports_every_bad_pool() {
    // Arrange / Act / Assert
    for (name, body) in rejected_pool_configs() {
        let config: Config = toml::from_str(&body).expect("fixture parses");
        let report = crate::commands::config::validation_report(&config, Some(&body));
        assert!(
            !report.errors.is_empty(),
            "config check must report `{name}`"
        );
        if let Some(member) = named_member(name) {
            assert!(
                report
                    .errors
                    .iter()
                    .any(|e| e.contains(&format!("`{member}`"))),
                "config check must name `{member}` for `{name}`: {:?}",
                report.errors
            );
        }
    }

    let body = accepted_pool_config();
    let config: Config = toml::from_str(&body).expect("fixture parses");
    let report = crate::commands::config::validation_report(&config, Some(&body));
    assert!(
        report.errors.is_empty(),
        "a well-formed pool must pass config check: {:?}",
        report.errors
    );
}

// -----------------------------------------------------------------------
// A PREVIOUS-version or versionless config on this binary: every load
// surface refuses at the version preflight with the shared remediation.
// Critically it must NEVER surface as an unknown-field parse error -- the
// retired provider-level `seat_selection` is exactly such a field now, and
// burying the version break behind "unknown field" leaves the operator with
// no actionable next step.
// -----------------------------------------------------------------------

/// The previous schema version, carrying the provider-level `seat_selection`
/// this build retired. Named `PREVIOUS` rather than a literal so the fixture
/// tracks the const.
fn previous_version_config_with_retired_key() -> String {
    format!(
        "version = {}\n\
         [providers.anthropic-managed]\n\
         format = \"anthropic-messages\"\n\
         base_url = \"https://api.anthropic.com\"\n\
         credential = \"oauth://anthropic\"\n\
         auth = \"bearer\"\n\
         seat_selection = \"fill-first\"\n",
        CURRENT_CONFIG_VERSION - 1
    )
}

/// The previous schema version with no retired key at all -- the version
/// break alone must still be what the operator is told about.
fn previous_version_config_plain() -> String {
    format!(
        "version = {}\n[server]\nhost = \"127.0.0.1\"\nport = 0\n",
        CURRENT_CONFIG_VERSION - 1
    )
}

/// A config with no `version` key, carrying the same retired key: the missing
/// stamp, not the key, must be what the operator is told about.
fn versionless_config_with_retired_key() -> String {
    previous_version_config_with_retired_key()
        .split_once('\n')
        .expect("fixture starts with a version line")
        .1
        .to_string()
}

/// Whether a load error is the version-preflight refusal opening with
/// `opening` and ending in the shared remediation, and not a parse
/// diagnostic about an unknown field.
fn names_version_refusal(err: &str, opening: &str) -> bool {
    err.contains(opening)
        && err.contains(routectl_router::CONFIG_VERSION_REMEDIATION)
        && !err.contains("unknown field")
}

/// Every refused-version fixture with the message opening it must yield.
fn refused_version_rows() -> Vec<(&'static str, String, String)> {
    let too_old = format!(
        "config version {} is no longer supported",
        CURRENT_CONFIG_VERSION - 1
    );
    vec![
        (
            "previous version with the retired key",
            previous_version_config_with_retired_key(),
            too_old.clone(),
        ),
        (
            "previous version plain",
            previous_version_config_plain(),
            too_old,
        ),
        (
            "versionless with the retired key",
            versionless_config_with_retired_key(),
            "config version missing".to_string(),
        ),
    ]
}

#[test]
#[serial_test::serial]
fn cold_start_on_a_refused_version_config_names_the_remediation() {
    for (name, body, opening) in refused_version_rows() {
        // Arrange
        let dir = tempfile::tempdir().expect("tempdir");
        let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
        let cfg_path = dir.path().join("config.toml");
        std::fs::write(&cfg_path, &body).expect("write config.toml");

        // Act: the loader `serve` runs at cold start.
        let err = match load_effective_config(&cfg_path) {
            Ok(_) => panic!("a refused-version config must not load ({name})"),
            Err(e) => e,
        };

        // Assert
        assert!(
            names_version_refusal(&err, &opening),
            "a refused-version config ({name}) must yield the version refusal, \
             not a parse error: {err}"
        );
        assert_eq!(
            std::fs::read_to_string(&cfg_path).expect("read config after refusal"),
            body,
            "{name}: bytes unchanged"
        );
    }
}

#[test]
#[serial_test::serial]
fn config_check_on_a_refused_version_config_names_the_remediation() {
    for (name, body, opening) in refused_version_rows() {
        // Arrange
        let dir = tempfile::tempdir().expect("tempdir");
        let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
        let cfg_path = dir.path().join("config.toml");
        std::fs::write(&cfg_path, &body).expect("write config.toml");

        // Act: `config check` parses through the same shared preflight.
        let err = parse_config_only(&cfg_path)
            .err()
            .unwrap_or_else(|| panic!("config check must refuse ({name})"));

        // Assert
        assert!(
            names_version_refusal(&err, &opening),
            "config check on a refused-version config ({name}) must yield the \
             version refusal, not a parse error: {err}"
        );
        assert_eq!(
            std::fs::read_to_string(&cfg_path).expect("read config after refusal"),
            body,
            "{name}: bytes unchanged"
        );
    }
}

#[test]
#[serial_test::serial]
fn a_hot_reload_of_a_refused_version_config_is_declined() {
    for (name, body, opening) in refused_version_rows() {
        // Arrange
        let dir = tempfile::tempdir().expect("tempdir");
        let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
        let cfg_path = dir.path().join("config.toml");
        std::fs::write(&cfg_path, &body).expect("write config.toml");

        // Act
        let mut loaded = None;
        let events = routectl_testkit::capture_events(|| {
            loaded = Some(read_parse_validate_config(&cfg_path));
        });

        // Assert: a None keeps the running router live, and the rejection is
        // announced rather than silent.
        assert!(
            matches!(
                loaded.expect("the loader ran"),
                Err(ReloadFailure::ConfigLoadFailed)
            ),
            "a reload of a refused-version config ({name}) must be declined so \
             the running router stays live"
        );
        assert!(
            events.iter().any(|e| e.level == tracing::Level::WARN
                && e.fields
                    .iter()
                    .any(|(k, v)| k == "error" && names_version_refusal(v, &opening))),
            "a declined reload must say why ({name}): {events:?}"
        );
        assert_eq!(
            std::fs::read_to_string(&cfg_path).expect("read config after refusal"),
            body,
            "{name}: bytes unchanged"
        );
    }
}

// -----------------------------------------------------------------------
// A current-version config carrying a key retired in that version is
// refused on every load path with the retired path named, never its value.
// -----------------------------------------------------------------------

/// Must never surface in a load error: the retired lists are free-form and
/// an operator may have pasted anything into them.
const RETIRED_VALUE_CANARY: &str = "sk-canary-0123456789abcdef";

/// Where a retired key is spliced into [`config_with`].
#[derive(Clone, Copy)]
enum Splice {
    Provider,
    Model,
    TopLevel,
}

/// A loadable config with `extra` spliced into the provider entry, the
/// model entry, or a trailing top-level table. The retired-key preflight
/// runs before deserialization, so with the right version it is what
/// refuses a retired key, ahead of any "unknown field" diagnostic.
fn config_with(version: u32, at: Splice, extra: &str) -> String {
    let (provider, model, tail) = match at {
        Splice::Provider => (extra, "", ""),
        Splice::Model => ("", extra, ""),
        Splice::TopLevel => ("", "", extra),
    };
    format!(
        "version = {version}\n\
         [providers.fast]\n\
         format = \"openai-chat\"\n\
         base_url = \"http://127.0.0.1:1\"\n\
         credential = \"env://ROUTECTL_TEST_UNSET_KEY\"\n\
         auth = \"bearer\"\n\
         {provider}\
         [models.gpt]\n\
         provider = \"fast\"\n\
         upstream = \"gpt-4o\"\n\
         {model}\
         [aliases]\n\
         default = \"gpt\"\n\
         {tail}"
    )
}

/// One row per retired path: the path the error must name, and the
/// current-version config carrying it.
fn retired_key_rows() -> Vec<(&'static str, String)> {
    let list = format!("[\"{RETIRED_VALUE_CANARY}\"]");
    vec![
        (
            "bedrock",
            config_with(
                CURRENT_CONFIG_VERSION,
                Splice::TopLevel,
                &format!("[bedrock]\nallowed_betas = {list}\n"),
            ),
        ),
        (
            "providers.fast.allowed_betas",
            config_with(
                CURRENT_CONFIG_VERSION,
                Splice::Provider,
                &format!("allowed_betas = {list}\n"),
            ),
        ),
        (
            "providers.fast.unsupported_features",
            config_with(
                CURRENT_CONFIG_VERSION,
                Splice::Provider,
                &format!("unsupported_features = {list}\n"),
            ),
        ),
        (
            "models.gpt.unsupported_features",
            config_with(
                CURRENT_CONFIG_VERSION,
                Splice::Model,
                &format!("unsupported_features = {list}\n"),
            ),
        ),
    ]
}

fn assert_names_retired_path(path: &str, err: &str) {
    assert!(
        err.contains(&format!("`{path}` is retired: ")),
        "the error must name `{path}`: {err}"
    );
    assert!(
        err.lines()
            .any(|line| line.starts_with(&format!("`{path}` ")) && line.ends_with("; delete it")),
        "the error must say to delete the key: {err}"
    );
    assert!(
        !err.contains("migrate"),
        "the error must not name a removed command: {err}"
    );
    assert!(
        !err.contains(RETIRED_VALUE_CANARY),
        "the error must not echo the retired value: {err}"
    );
}

#[test]
#[serial_test::serial]
fn cold_start_refuses_each_retired_key_by_path() {
    for (path, body) in retired_key_rows() {
        // Arrange
        let dir = tempfile::tempdir().expect("tempdir");
        let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
        let cfg_path = dir.path().join("config.toml");
        std::fs::write(&cfg_path, &body).expect("write config.toml");

        // Act: the loader `serve` runs at cold start.
        let err = match load_effective_config(&cfg_path) {
            Ok(_) => panic!("a config carrying `{path}` must not load"),
            Err(e) => e,
        };

        // Assert
        assert_names_retired_path(path, &err);
    }
}

/// Positive control for the rows above: the same fixture with nothing
/// retired spliced in loads, so each refusal is the retired key's doing.
#[test]
#[serial_test::serial]
fn cold_start_loads_the_fixture_without_a_retired_key() {
    let dir = tempfile::tempdir().expect("tempdir");
    let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
    let cfg_path = dir.path().join("config.toml");
    let body = config_with(CURRENT_CONFIG_VERSION, Splice::TopLevel, "");
    std::fs::write(&cfg_path, body).expect("write config.toml");

    if let Err(e) = load_effective_config(&cfg_path) {
        panic!("the clean fixture must load: {e}");
    }
}

#[test]
#[serial_test::serial]
fn config_check_refuses_each_retired_key_by_path() {
    for (path, body) in retired_key_rows() {
        // Arrange
        let dir = tempfile::tempdir().expect("tempdir");
        let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
        let cfg_path = dir.path().join("config.toml");
        std::fs::write(&cfg_path, &body).expect("write config.toml");

        // Act: `config check` and doctor parse through this seam.
        let err = parse_config_only(&cfg_path)
            .err()
            .unwrap_or_else(|| panic!("config check must refuse `{path}`"));

        // Assert
        assert_names_retired_path(path, &err);
    }
}

#[test]
#[serial_test::serial]
fn a_hot_reload_carrying_a_retired_key_is_declined() {
    for (path, body) in retired_key_rows() {
        // Arrange
        let dir = tempfile::tempdir().expect("tempdir");
        let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
        let cfg_path = dir.path().join("config.toml");
        std::fs::write(&cfg_path, &body).expect("write config.toml");

        // Act
        let mut loaded = None;
        let events = routectl_testkit::capture_events(|| {
            loaded = Some(read_parse_validate_config(&cfg_path));
        });

        // Assert: a None keeps the running router live.
        assert!(
            matches!(
                loaded.expect("the loader ran"),
                Err(ReloadFailure::ConfigLoadFailed)
            ),
            "a reload carrying `{path}` must be declined so the running router \
             stays live"
        );
        assert!(
            events.iter().any(|e| e.level == tracing::Level::WARN),
            "a declined reload must say so (`{path}`)"
        );
    }
}

/// A previous-version file carrying a retired key is told its version is
/// refused: the version preflight runs first, so neither the retired-key message nor an
/// "unknown field" diagnostic reaches the operator.
#[test]
#[serial_test::serial]
fn a_previous_version_file_with_a_retired_key_names_the_version_refusal() {
    let body = config_with(
        CURRENT_CONFIG_VERSION - 1,
        Splice::Provider,
        "unsupported_features = [\"web_search\"]\n",
    );
    let dir = tempfile::tempdir().expect("tempdir");
    let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
    let cfg_path = dir.path().join("config.toml");
    std::fs::write(&cfg_path, &body).expect("write config.toml");

    let err = match load_effective_config(&cfg_path) {
        Ok(_) => panic!("a previous-version config must not load"),
        Err(e) => e,
    };

    let opening = format!(
        "config version {} is no longer supported",
        CURRENT_CONFIG_VERSION - 1
    );
    assert!(names_version_refusal(&err, &opening), "err: {err}");
    assert!(!err.contains("is retired"), "err: {err}");
}

/// A leftover `catalog_overlay.json` in the config folder is not read: cold
/// start and hot reload both load a valid config beside one that no longer
/// parses.
#[test]
#[serial_test::serial]
fn cold_start_and_reload_ignore_a_leftover_overlay_file() {
    // Arrange: a valid config beside an unparseable leftover overlay.
    let dir = tempfile::tempdir().expect("tempdir");
    let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
    let config_dir = dir.path().join("routectl");
    std::fs::create_dir_all(&config_dir).expect("create config dir");
    let cfg_path = config_dir.join("config.toml");
    std::fs::write(
        &cfg_path,
        format!(
            "version = {CURRENT_CONFIG_VERSION}\n[server]\nhost = \"127.0.0.1\"\nport = 4000\n"
        ),
    )
    .expect("write config.toml");
    std::fs::write(config_dir.join("catalog_overlay.json"), b"not json {{{")
        .expect("write leftover overlay");

    // Act
    let cold = load_effective_config(&cfg_path);
    let reload = read_parse_validate_config(&cfg_path);

    // Assert
    assert!(cold.is_ok(), "cold start: {:?}", cold.err());
    assert!(reload.is_ok(), "reload: {:?}", reload.err());
}

/// The loader hands back the exact text it parsed, so a caller that needs
/// the raw file renders from the same revision as the typed config.
#[test]
fn load_returns_the_text_it_parsed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cfg_path = dir.path().join("config.toml");
    let body = format!("version = {CURRENT_CONFIG_VERSION}\n[server]\nport = 9012\n");
    std::fs::write(&cfg_path, &body).expect("write config.toml");

    let loaded = load_effective_config(&cfg_path).expect("load must succeed");

    assert_eq!(loaded.raw_text, body);
    assert_eq!(loaded.config.server.port, 9012);
}
