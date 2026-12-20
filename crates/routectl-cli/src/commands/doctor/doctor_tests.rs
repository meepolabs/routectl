use std::collections::BTreeMap;
use std::path::PathBuf;

use routectl_auth::{OAuthError, OAuthStore};
use routectl_providers::anthropic_api::AuthKind;
use routectl_router::{
    AliasValue, CONFIG_VERSION_REMEDIATION, CURRENT_CONFIG_VERSION, ModelEntry, ProviderEntry,
};
use routectl_testkit::ScopedEnv;

use crate::commands::parse_error_redaction::redact_config_load_error;
use routectl_router::prices::shipped_table;

use super::gather::{
    derive_knob_rows, derive_pricing_rows, gather_capability_matrix, gather_context,
    gather_context_no_network, gather_orphan_seats, gather_orphan_secrets, gather_secret_checks,
    sanitize_store_open_error,
};
use super::matrix::build_capability_matrix_panel;
use super::sections::{
    secret_finding, section_auth, section_capability, section_config, section_probe,
    section_seat_orphans, section_seat_pools, section_secret_orphans, section_version,
};
use super::*;
use crate::commands::rerun::{
    NO_EXACT_COMMAND, NO_EXACT_CONFIG_PATH, NO_EXACT_LOGIN_COMMAND,
    NO_EXACT_LOGOUT_COMMAND_UNUSED_SEAT, NO_EXACT_LOGOUT_COMMAND_UNUSED_SEAT_OTHER,
};

pub(super) fn token_record(expires_at: u64) -> TokenRecord {
    token_record_with_refresh(expires_at, "rtok")
}

/// A seat whose access token is expired AND carries no refresh token,
/// so it is genuinely unusable without a fresh login.
fn token_record_no_refresh(expires_at: u64) -> TokenRecord {
    token_record_with_refresh(expires_at, "")
}

fn token_record_with_refresh(expires_at: u64, refresh: &str) -> TokenRecord {
    let json = serde_json::json!({
        "access_token": "tok",
        "refresh_token": refresh,
        "token_type": "Bearer",
        "expires_at_unix": expires_at,
        "scopes": ["user:inference"],
        "account": { "email": "a@example.com", "account_id": "acct-x" },
        "obtained_at_unix": 0,
    });
    serde_json::from_value(json).expect("valid TokenRecord json")
}

/// A cache report that evaluated a ledger holding no lanes.
pub(super) fn empty_cache_report() -> crate::cache_ignore::CacheIgnoreReport {
    crate::cache_ignore::CacheIgnoreReport {
        window: crate::cache_ignore::CacheIgnoreWindow::ending_at(0),
        status: crate::cache_ignore::CacheIgnoreStatus::Evaluated,
        lanes: Vec::new(),
        evaluated: Vec::new(),
        not_evaluated: Vec::new(),
        truncated: false,
    }
}

pub(super) fn ctx(
    config: Config,
    raw_config: Option<&str>,
    probes: Vec<(&'static str, LocalProbe)>,
    seats: Vec<(String, TokenRecord)>,
) -> DoctorContext {
    let capability = CapabilityInputs {
        panel_unavailable: None,
    };
    let view = routectl_router::derive_effective_view(&config, None, shipped_table());
    let pricing = derive_pricing_rows(&config, &view);
    let knobs = derive_knob_rows(
        &config,
        &view,
        &CapabilityMatrixSource::Unavailable("no_data"),
    );
    let tuning = view.tuning;
    DoctorContext {
        config,
        raw_config: raw_config.map(str::to_string),
        config_load_error: None,
        accepted_config_version: None,
        probes,
        seats,
        auth_store_error: None,
        secret_checks: Vec::new(),
        orphan_secrets: Vec::new(),
        orphan_seats: Vec::new(),
        probe_results: Vec::new(),
        would_trim: None,
        cache_ignore: empty_cache_report(),
        now_unix: 1_000,
        binary_version: "test",
        capability,
        capability_matrix: CapabilityMatrixSource::Unavailable("no_data"),
        matrix_origin: MatrixOrigin::LedgerReplay,
        beta_seed: routectl_router::BetaSeedScope::EMPTY,
        pricing,
        knobs,
        tuning,
        reload_failure: None,
        parked_seats: Vec::new(),
        unusable_seats: Vec::new(),
        leftover_catalog_files: Vec::new(),
        login_config: None,
        legacy_folders: Vec::new(),
    }
}

/// A config whose alias table reaches an `oauth://anthropic`-backed
/// provider, so the anthropic inventory entry is `referenced_by_aliases`.
fn config_referencing_anthropic() -> Config {
    let mut cfg = Config::default();
    cfg.providers.insert(
        "anthropic".to_string(),
        ProviderEntry::anthropic_api("oauth://anthropic").with_auth_kind(AuthKind::OauthBearer),
    );
    cfg.models.insert(
        "sonnet".to_string(),
        ModelEntry::new("anthropic", "claude-sonnet-4-5"),
    );
    cfg.aliases.insert(
        "default".to_string(),
        AliasValue::Single("sonnet".to_string()),
    );
    cfg
}

fn find<'a>(findings: &'a [Finding], section: &str, name: &str) -> &'a Finding {
    findings
        .iter()
        .find(|f| f.section == section && f.name == name)
        .unwrap_or_else(|| panic!("missing finding {section}/{name}"))
}

#[test]
fn every_warn_or_fail_finding_carries_remediation() {
    let cfg = config_referencing_anthropic();
    let context = ctx(
        cfg,
        Some("version = 1\n"),
        vec![("anthropic", LocalProbe::Missing)],
        Vec::new(),
    );
    let report = build_report(&context);
    for f in &report.findings {
        if matches!(f.status, Status::Warn | Status::Fail) {
            assert!(
                f.remediation.is_some(),
                "{}/{} is {:?} but has no remediation",
                f.section,
                f.name,
                f.status
            );
        }
    }
}

#[test]
fn activated_provider_maps_to_pass_without_remediation() {
    let cfg = config_referencing_anthropic();
    let context = ctx(
        cfg,
        Some(&current_version_stamp()),
        vec![("anthropic", LocalProbe::Present)],
        Vec::new(),
    );
    let report = build_report(&context);
    let f = find(&report.findings, "inventory", "anthropic");
    assert_eq!(f.status, Status::Pass);
    assert!(f.remediation.is_none());
}

#[test]
fn referenced_unresolved_provider_warns_with_login_remediation() {
    let cfg = config_referencing_anthropic();
    let context = ctx(
        cfg,
        Some(&current_version_stamp()),
        vec![("anthropic", LocalProbe::Missing)],
        Vec::new(),
    );
    let report = build_report(&context);
    let f = find(&report.findings, "inventory", "anthropic");
    assert_eq!(f.status, Status::Warn);
    assert!(
        f.remediation
            .as_deref()
            .unwrap()
            .contains("routectl login anthropic"),
        "expected login remediation, got {:?}",
        f.remediation
    );
}

#[test]
fn not_cataloged_reason_gets_a_feature_off_remediation() {
    // `NotCataloged` fires when no config in this build can name the
    // oauth id's kind at all -- pinned here with a fabricated id that
    // `provider_kind_for_oauth_id` maps to nothing, the same condition a
    // real build hits when the owning cargo feature is compiled out.
    let mut cfg = Config::default();
    cfg.providers.insert(
        "ghost".to_string(),
        ProviderEntry::anthropic_api("oauth://not-a-real-provider"),
    );
    cfg.models.insert(
        "ghost-model".to_string(),
        ModelEntry::new("ghost", "claude-sonnet-4-5"),
    );
    cfg.aliases.insert(
        "default".to_string(),
        AliasValue::Single("ghost-model".to_string()),
    );
    let context = ctx(
        cfg,
        Some(&current_version_stamp()),
        vec![("not-a-real-provider", LocalProbe::Present)],
        Vec::new(),
    );
    let report = build_report(&context);
    let f = find(&report.findings, "inventory", "not-a-real-provider");
    assert_eq!(f.status, Status::Warn);
    assert_eq!(
        f.remediation.as_deref(),
        Some(
            "no `[providers.X]` block in this build can declare this provider's kind; \
             rebuild routectl with the owning cargo feature enabled"
        )
    );
}

#[test]
fn unreferenced_unresolved_provider_is_pass_without_remediation() {
    let context = ctx(
        Config::default(),
        Some(&current_version_stamp()),
        vec![("anthropic", LocalProbe::Missing)],
        Vec::new(),
    );
    let report = build_report(&context);
    let f = find(&report.findings, "inventory", "anthropic");
    assert_eq!(f.status, Status::Pass);
    assert!(f.remediation.is_none());
}

#[test]
fn refused_version_fails_with_the_shared_remediation() {
    let previous = format!("version = {}\n", CURRENT_CONFIG_VERSION - 1);
    for (name, raw, detail) in [
        (
            "previous version",
            previous.as_str(),
            format!(
                "config schema v{}, this binary expects v{CURRENT_CONFIG_VERSION}",
                CURRENT_CONFIG_VERSION - 1
            ),
        ),
        (
            "versionless",
            "[server]\n",
            format!("config schema version missing, this binary expects v{CURRENT_CONFIG_VERSION}"),
        ),
    ] {
        // Arrange
        let context = ctx(Config::default(), Some(raw), Vec::new(), Vec::new());

        // Act
        let findings = section_version(&context);

        // Assert
        assert_eq!(findings.len(), 1, "{name}");
        assert_eq!(findings[0].status, Status::Fail, "{name}");
        assert_eq!(findings[0].detail, detail, "{name}");
        assert_eq!(
            findings[0].remediation.as_deref(),
            Some(CONFIG_VERSION_REMEDIATION),
            "{name}"
        );
    }
}

/// The `version` stamp the running build writes, as raw config text: every
/// fixture whose raw config must PASS the version preflight renders from the
/// const, so a schema bump needs no fixture edit here.
pub(super) fn current_version_stamp() -> String {
    format!("version = {CURRENT_CONFIG_VERSION}\n")
}

#[test]
fn version_current_passes() {
    let raw = current_version_stamp();
    let context = ctx(Config::default(), Some(&raw), Vec::new(), Vec::new());
    let findings = section_version(&context);
    assert_eq!(findings[0].status, Status::Pass);
    assert!(findings[0].remediation.is_none());
}

#[test]
fn present_but_broken_config_reports_fail_not_pass() {
    // preflight reads only the `version` key and returns Ok, but the
    // typed load failed for another reason: the section must Fail, not
    // pass on the raw version -- a present-but-broken config is not
    // healthy.
    let mut context = ctx(
        Config::default(),
        Some(&current_version_stamp()),
        Vec::new(),
        Vec::new(),
    );
    context.config_load_error = Some("config parse error: unknown field `bogus`".to_string());
    let findings = section_version(&context);
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0].status, Status::Fail);
    assert!(
        findings[0].detail.contains("bogus"),
        "expected the real load error in the detail, got {:?}",
        findings[0].detail
    );
    assert!(findings[0].remediation.is_some());
}

#[test]
fn corrupted_store_reports_error_not_no_seats() {
    // A store that fails to open must surface its actionable error, not
    // be mislabeled as "nobody logged in".
    let mut context = ctx(
        Config::default(),
        Some(&current_version_stamp()),
        Vec::new(),
        Vec::new(),
    );
    context.auth_store_error =
        Some("oauth credentials file at /x/credentials.json is corrupted: bad json".to_string());
    let findings = section_auth(&context);
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0].status, Status::Fail);
    assert!(
        findings[0].detail.contains("corrupted"),
        "expected the store error in the detail, got {:?}",
        findings[0].detail
    );
    assert!(
        !findings[0].detail.contains("no oauth providers"),
        "must not fall back to the generic no-seats message"
    );
    assert!(findings[0].remediation.is_some());
}

#[test]
fn no_seats_warns_without_inheriting_exit_two() {
    let context = ctx(
        Config::default(),
        Some(&current_version_stamp()),
        Vec::new(),
        Vec::new(),
    );
    let findings = section_auth(&context);
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0].status, Status::Warn);
    // The no-seat state is a Warn -> overall_exit is 0, NOT whoami's 2.
    assert_eq!(overall_exit(&findings), 0);
}

#[test]
fn expired_seat_warns_valid_seat_passes() {
    let seats = vec![
        ("anthropic".to_string(), token_record(2_000)),
        ("codex#work".to_string(), token_record_no_refresh(500)),
    ];
    let context = ctx(
        Config::default(),
        Some(&current_version_stamp()),
        Vec::new(),
        seats,
    );
    let findings = section_auth(&context);
    assert_eq!(find(&findings, "auth", "anthropic").status, Status::Pass);
    let expired = find(&findings, "auth", "codex#work");
    assert_eq!(expired.status, Status::Warn);
    assert!(
        expired
            .remediation
            .as_deref()
            .unwrap()
            .contains("routectl login codex")
    );
}

/// An expired seat's remediation logs in that same seat: the labeled seat's
/// command carries its `--label`, a label the shell would split is quoted, a
/// non-default config file is named, and a label with no exact printable form
/// gets no command at all, not even a partial one. The command sits inside
/// backticks, so one holding a backtick is not shown either.
///
/// Mutation check: drop `.option("--label", label)` from
/// `seat_login_command` -> the labeled rows go red; drop the backtick check
/// -> the backtick row goes red.
#[test]
fn an_expired_seat_remediation_names_the_login_for_that_seat() {
    const UNPRINTABLE: &str = NO_EXACT_LOGIN_COMMAND;
    let rows: &[(&str, &str, Option<&str>, &str)] = &[
        (
            "default seat",
            "anthropic",
            None,
            "run `routectl login anthropic` to renew this seat",
        ),
        (
            "labeled seat",
            "anthropic#work",
            None,
            "run `routectl login anthropic --label work` to renew this seat",
        ),
        (
            "label the shell would split",
            "anthropic#bob's seat",
            None,
            "run `routectl login anthropic --label 'bob'\\''s seat'` to renew this seat",
        ),
        (
            "label with a control character",
            "anthropic#wo\u{1b}[2Jrk",
            None,
            UNPRINTABLE,
        ),
        (
            "non-default config file",
            "anthropic#work",
            Some("/srv/rc/my config.toml"),
            "run `routectl --config '/srv/rc/my config.toml' login anthropic --label work` \
             to renew this seat",
        ),
        (
            "config path with U+200B",
            "anthropic#work",
            Some("/srv/rc/my\u{200b}config.toml"),
            NO_EXACT_CONFIG_PATH,
        ),
        (
            "label and config path both with U+200B",
            "anthropic#wo\u{200b}rk",
            Some("/srv/rc/my\u{200b}config.toml"),
            UNPRINTABLE,
        ),
        (
            "label with a backtick",
            "anthropic#a`x`b",
            None,
            NO_EXACT_COMMAND,
        ),
        (
            "config path with a backtick",
            "anthropic#work",
            Some("/srv/rc/my`config.toml"),
            NO_EXACT_COMMAND,
        ),
        (
            "provider with U+200B, plain label",
            "anthro\u{200b}pic#work",
            None,
            NO_EXACT_COMMAND,
        ),
        (
            "provider with U+200B, no label",
            "anthro\u{200b}pic",
            None,
            NO_EXACT_COMMAND,
        ),
        (
            "provider and label with U+200B",
            "anthro\u{200b}pic#wo\u{200b}rk",
            None,
            NO_EXACT_COMMAND,
        ),
    ];
    for (row, key, config, remediation) in rows {
        // Arrange
        let mut context = ctx(
            Config::default(),
            Some(&current_version_stamp()),
            Vec::new(),
            vec![((*key).to_string(), token_record_no_refresh(500))],
        );
        context.login_config = config.map(PathBuf::from);

        // Act
        let findings = section_auth(&context);

        // Assert
        assert_eq!(findings.len(), 1, "row `{row}`: {findings:?}");
        assert_eq!(findings[0].status, Status::Warn, "row `{row}`");
        assert_eq!(
            findings[0].remediation.as_deref(),
            Some(*remediation),
            "row `{row}`"
        );
        if [UNPRINTABLE, NO_EXACT_CONFIG_PATH, NO_EXACT_COMMAND].contains(remediation) {
            let printed = findings[0].remediation.as_deref().unwrap_or_default();
            assert!(
                !printed.contains('`') && !printed.contains("routectl "),
                "row `{row}`: a command was printed: {printed:?}"
            );
        }
    }
}

#[tokio::test]
async fn one_credential_state_agrees_across_report_surfaces() {
    // A credential with an expired access token but a stored refresh
    // token is locally usable -- it can be renewed without a fresh
    // login. Every report surface derives that one state from the shared
    // `is_locally_usable` predicate (inventory via the real `probe_local`,
    // config via the stored seat the ref names, auth directly), so they
    // cannot contradict one another for the same credential.
    use routectl_auth::oauth::types::CredentialsFile;

    let now = routectl_auth::oauth::types::unix_now();
    let rec = token_record(now.saturating_sub(100));

    // Seed a real store on disk and take the live probe, so the
    // config/inventory surfaces are exercised through the actual
    // derivation rather than a hand-rolled stand-in.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("credentials.json");
    let mut file = CredentialsFile::empty();
    file.upsert("anthropic", rec.clone());
    std::fs::write(&path, serde_json::to_string(&file).unwrap()).unwrap();
    set_mode(&path, 0o600);
    let store = OAuthStore::open(&path).await.unwrap();
    let probe = store.probe_local("anthropic").await;
    assert_eq!(
        probe,
        LocalProbe::Present,
        "an expired-but-refreshable seat probes as Present"
    );

    let cfg = config_referencing_anthropic();
    let secret_checks = gather_secret_checks(&cfg, Some(&store.list().await), now);
    let mut context = ctx(
        cfg,
        Some(&current_version_stamp()),
        vec![("anthropic", probe)],
        vec![("anthropic".to_string(), rec)],
    );
    context.secret_checks = secret_checks;
    context.now_unix = now;

    let report = build_report(&context);

    // Inventory: usable -> Activated.
    assert_eq!(
        find(&report.findings, "inventory", "anthropic").status,
        Status::Pass,
        "inventory must show the credential as usable"
    );
    // Config: the oauth:// reference resolves.
    assert_eq!(
        find(&report.findings, "config", "anthropic").status,
        Status::Pass,
        "config must show the credential reference as resolving"
    );
    // Auth: logged in -- never "access token expired", which would
    // contradict the present state the other two surfaces show.
    let auth = find(&report.findings, "auth", "anthropic");
    assert_eq!(auth.status, Status::Pass, "auth must agree it is usable");
    assert!(
        !auth.detail.contains("expired"),
        "auth must not contradict the present state: {}",
        auth.detail
    );
}

#[test]
fn capability_section_drops_absorbed_findings_on_default_config() {
    // On a default config the capability SECTION contributes nothing: the
    // override / learned lines are now structured cells on the
    // matrix panel, and there is no legacy key to nudge.
    let context = ctx(
        Config::default(),
        Some(&current_version_stamp()),
        Vec::new(),
        Vec::new(),
    );
    let report = build_report(&context);
    assert!(
        !report.findings.iter().any(|f| f.section == "capability"),
        "capability section must contribute no findings on a default config"
    );
    let text = render_human(&report).join("\n");
    // The superseded finding content is gone.
    assert!(
        !text.contains("runtime-only"),
        "superseded learned line must be gone: {text}"
    );
    assert!(
        !text.contains("no catalog capability priors present"),
        "superseded priors note must be gone: {text}"
    );
    // The matrix panel renders in its place.
    assert!(
        text.contains("capability matrix:"),
        "capability matrix panel missing: {text}"
    );
}

/// A config with a provider-scoped override carrying both an `unsupported`
/// and a `force_supported` entry, so the registry snapshot carries a
/// route-away row and a forced-supported row.
fn config_with_overrides() -> Config {
    toml::from_str(
        "version = 3\n\
         [providers.p]\n\
         format = \"openai-chat\"\n\
         base_url = \"https://x\"\n\
         credential = \"literal:k\"\n\
         auth = \"bearer\"\n\
         [capability.overrides.p]\n\
         unsupported = [\"web_search\"]\n\
         force_supported = [\"structured_output\"]\n",
    )
    .expect("override config parses")
}

#[test]
fn override_cells_land_on_the_matrix_panel_with_source_tags() {
    let context = ctx(
        config_with_overrides(),
        Some(&current_version_stamp()),
        Vec::new(),
        Vec::new(),
    );
    // The capability SECTION no longer emits an override finding.
    let findings = section_capability(&context);
    assert!(
        !findings.iter().any(|f| f.name == "p"),
        "override rows must no longer be findings"
    );
    assert_eq!(overall_exit(&findings), 0);

    // The provider-scoped overrides land as forced cells on every lane of
    // provider `p` in the matrix panel. `config_with_overrides` has no
    // [models] table, so there is no routed lane to carry them; assert the
    // panel builds and the resolver vocabulary is what the cells would use.
    let panel = build_capability_matrix_panel(&context);
    assert!(
        panel.columns.iter().any(|c| c == "web_search"),
        "well-known columns present: {:?}",
        panel.columns
    );
}

#[test]
fn config_load_error_routes_through_redactor_to_unavailable() {
    // A TOML parse error whose diagnostic inlines a `literal:` secret in
    // the source-line preview. The capability inputs receive the
    // ALREADY-redacted string (redact_config_load_error), mirroring the
    // gather path; assert the secret never reaches the finding.
    let raw = "config parse error in `/home/x/config.toml`: TOML parse error at line 2, column 1\n  |\n2 | api_key_ref = \"literal:sk-super-secret\"\n  | ^\ninvalid type: string, expected integer\n";
    let redacted = redact_config_load_error(raw);
    let inputs = CapabilityInputs {
        panel_unavailable: Some(redacted),
    };
    let context = DoctorContext {
        capability: inputs,
        ..ctx(Config::default(), Some("x"), Vec::new(), Vec::new())
    };
    let findings = section_capability(&context);
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0].name, "panel");
    assert_eq!(findings[0].status, Status::Warn);
    assert!(findings[0].detail.contains("unavailable"));
    assert!(
        !findings[0].detail.contains("sk-super-secret"),
        "secret leaked into unavailable finding: {}",
        findings[0].detail
    );
    // Never flips the exit code.
    assert_eq!(overall_exit(&findings), 0);
}

#[test]
fn capability_section_emits_no_finding_for_a_loaded_config() {
    let config: Config = toml::from_str(
        "version = 3\n\
         [providers.p]\n\
         format = \"openai-chat\"\n\
         base_url = \"https://x\"\n\
         credential = \"literal:k\"\n\
         auth = \"bearer\"\n\
         [capability.overrides.p]\n\
         unsupported = [\"web_search\"]\n",
    )
    .expect("config parses");
    let context = ctx(
        config,
        Some(&current_version_stamp()),
        Vec::new(),
        Vec::new(),
    );

    let findings = section_capability(&context);

    assert!(findings.is_empty(), "{findings:?}");
}

const LEARNING_OFF_DETAIL: &str = "Learning is off. Stored entries are not used or updated. \
     Eligible requests can still be repaired after rejection, within the per-request limit.";

const LEARNING_OFF_REMEDIATION: &str =
    "set `[capability] enabled = true` to learn and apply capability verdicts again";

/// A loaded config with capability learning switched off yields exactly one
/// Warn with the exact learning-off sentence and remediation; an enabled
/// config yields none. Neither moves the exit code. The sentence promises no
/// repair and no single retry.
///
/// Mutation checks: drop the disabled arm of `section_capability` -> the
/// `disabled` row goes red; restore any other detail text in
/// `capability_learning_off` -> red.
#[test]
fn capability_disabled_yields_one_warn_with_the_learning_off_sentence() {
    let rows: [(&str, Option<bool>, usize); 3] = [
        ("disabled", Some(false), 1),
        ("explicitly enabled", Some(true), 0),
        ("default enabled", None, 0),
    ];
    for (name, enabled, expected) in rows {
        // Arrange
        let mut config = Config::default();
        if let Some(enabled) = enabled {
            config.capability.enabled = enabled;
        }
        let context = ctx(
            config,
            Some(&current_version_stamp()),
            Vec::new(),
            Vec::new(),
        );

        // Act
        let findings = section_capability(&context);

        // Assert
        assert_eq!(findings.len(), expected, "{name}: {findings:?}");
        for finding in &findings {
            assert_eq!(finding.section, "capability", "{name}");
            assert_eq!(finding.name, "learning", "{name}");
            assert_eq!(finding.status, Status::Warn, "{name}");
            assert_eq!(finding.detail, LEARNING_OFF_DETAIL, "{name}");
            for promise in ["once", "will be repaired"] {
                assert!(!finding.detail.contains(promise), "{name}: {promise}");
            }
            assert_eq!(
                finding.remediation.as_deref(),
                Some(LEARNING_OFF_REMEDIATION),
                "{name}"
            );
        }
        assert_eq!(overall_exit(&findings), 0, "{name}");
    }
}

/// The full report carries the capability-off Warn and still exits 0.
#[test]
fn a_report_with_capability_learning_off_exits_zero() {
    let mut config = Config::default();
    config.capability.enabled = false;
    let context = ctx(
        config,
        Some(&current_version_stamp()),
        Vec::new(),
        Vec::new(),
    );

    let report = build_report(&context);

    let learning: Vec<&Finding> = report
        .findings
        .iter()
        .filter(|f| f.section == "capability" && f.name == "learning")
        .collect();
    assert_eq!(learning.len(), 1, "{:?}", report.findings);
    assert_eq!(learning[0].status, Status::Warn);
    assert_eq!(learning[0].detail, LEARNING_OFF_DETAIL);
    assert_eq!(overall_exit(&report.findings), 0);
}

/// The doctor `config` remediation for an `oauth://` ref naming a provider
/// this build cannot log in to is the same sentence the served seat fix
/// gives for that entry and provider.
///
/// Mutation check: restore the fixed "correct the provider id" text in the
/// `UnknownOauthProvider` arm of `secret_finding` -> red here.
#[test]
fn unknown_oauth_provider_remediation_matches_the_served_seat_fix() {
    // Arrange
    let cfg: Config = toml::from_str(
        "version = 3\n\
         [providers.gamma]\n\
         format = \"anthropic-messages\"\n\
         base_url = \"https://api.anthropic.com\"\n\
         credential = \"oauth://made-up\"\n\
         auth = \"x-api-key\"\n",
    )
    .expect("unknown-provider fixture parses");
    let checks = gather_secret_checks(&cfg, Some(&[]), 1_000);

    // Act
    let finding = secret_finding(&checks[0]);
    let served = SeatFix::of(&cfg, "gamma");

    // Assert
    assert_eq!(finding.status, Status::Warn);
    assert!(
        matches!(served, SeatFix::UnknownProvider { .. }),
        "{served:?}"
    );
    assert_eq!(finding.remediation, Some(served.remediation()));
    assert_eq!(
        finding.remediation.as_deref(),
        Some(
            "correct the unknown oauth provider `made-up` of provider entry `gamma`, then reload \
             the config"
        )
    );
}

#[test]
fn schema_version_is_thirty_two() {
    assert_eq!(SCHEMA_VERSION, 32);

    let context = ctx(
        config_with_overrides(),
        Some(&current_version_stamp()),
        Vec::new(),
        Vec::new(),
    );
    let report = build_report(&context);
    assert_eq!(report.schema_version, 32);

    // JSON mode carries the structured capability matrix panel; the
    // superseded override / prior / learned finding text is gone.
    let value = serde_json::to_value(&report).expect("serialize");
    let blob = value.to_string();
    assert!(
        blob.contains("capability_matrix"),
        "json missing the capability matrix panel"
    );
    assert!(
        !blob.contains("route-away"),
        "superseded override finding text must be gone"
    );
    assert!(
        !blob.contains("runtime-only"),
        "superseded learned line must be gone"
    );
}

#[test]
fn human_render_carries_status_battery_and_remediation() {
    let cfg = config_referencing_anthropic();
    let context = ctx(
        cfg,
        Some("version = 1\n"),
        vec![("anthropic", LocalProbe::Missing)],
        Vec::new(),
    );
    let report = build_report(&context);
    let text = render_human(&report).join("\n");
    assert!(text.contains("FAIL"), "expected a FAIL line: {text}");
    assert!(text.contains("WARN"), "expected a WARN line: {text}");
    assert!(text.contains("fix:"), "expected a remediation line: {text}");
    assert!(
        text.contains("summary: PASS"),
        "expected a summary line: {text}"
    );
}

#[test]
fn findings_sorted_deterministically_and_exit_matches() {
    let cfg = config_referencing_anthropic();
    let a = build_report(&ctx(
        cfg.clone(),
        Some(&current_version_stamp()),
        vec![
            ("anthropic", LocalProbe::Present),
            ("codex", LocalProbe::Missing),
        ],
        Vec::new(),
    ));
    let b = build_report(&ctx(
        cfg,
        Some(&current_version_stamp()),
        // Reversed probe order must not change the sorted output.
        vec![
            ("codex", LocalProbe::Missing),
            ("anthropic", LocalProbe::Present),
        ],
        Vec::new(),
    ));
    assert_eq!(a.findings, b.findings, "sort must be order-independent");
    assert_eq!(overall_exit(&a.findings), overall_exit(&b.findings));
    // No Fail here (v3 config, present anthropic) -> exit 0.
    assert_eq!(overall_exit(&a.findings), 0);
}

#[test]
fn json_report_carries_schema_version_findings_and_panels() {
    let context = ctx(
        Config::default(),
        Some(&current_version_stamp()),
        Vec::new(),
        Vec::new(),
    );
    let report = build_report(&context);
    let value: serde_json::Value = serde_json::to_value(&report).expect("serialize doctor report");
    let obj = value.as_object().expect("top-level object");
    assert!(obj.contains_key("schema_version"));
    assert!(obj["findings"].is_array());
    assert!(obj.contains_key("panels"));
}

fn a_panel() -> WouldTrimPanel {
    WouldTrimPanel {
        candidate_requests: 5,
        would_trim_tokens: 42_000,
        verdict_met: 2,
        verdict_unmet: 1,
        verdict_cold: 1,
        verdict_unpriced: 1,
    }
}

/// The probe section is one finding per configured provider, each mapped
/// through the shared `probe_finding` seam; every Fail/Warn carries a
/// remediation.
#[test]
fn probe_section_is_one_finding_per_provider_via_shared_mapping() {
    let mut context = ctx(
        Config::default(),
        Some(&current_version_stamp()),
        Vec::new(),
        Vec::new(),
    );
    context.probe_results = vec![
        ("reach".to_string(), ProbeOutcome::Reachable),
        (
            "authf".to_string(),
            ProbeOutcome::AuthFailed("not logged in".into()),
        ),
        ("nofree".to_string(), ProbeOutcome::UnsupportedFreeProbe),
    ];
    let findings = section_probe(&context);
    assert_eq!(findings.len(), 3, "one finding per provider");
    assert!(findings.iter().all(|f| f.section == "probe"));
    assert_eq!(find(&findings, "probe", "reach").status, Status::Pass);
    assert_eq!(find(&findings, "probe", "authf").status, Status::Fail);
    for f in &findings {
        if matches!(f.status, Status::Warn | Status::Fail) {
            assert!(
                f.remediation.is_some(),
                "{} probe finding must carry a remediation",
                f.name
            );
        }
    }
}

/// A forwarded provider probes as Skipped -> an informational Pass line,
/// not a WARN, and carries no remediation.
#[test]
fn forwarded_probe_is_informational_pass_not_warn() {
    let mut context = ctx(
        Config::default(),
        Some(&current_version_stamp()),
        Vec::new(),
        Vec::new(),
    );
    context.probe_results = vec![("fwd".to_string(), ProbeOutcome::Skipped("forwarded".into()))];
    let findings = section_probe(&context);
    let f = find(&findings, "probe", "fwd");
    assert_eq!(
        f.status,
        Status::Pass,
        "forwarded is informational, not WARN"
    );
    assert!(f.remediation.is_none());
}

/// A provider kind with no free reachability probe surfaces as WARN with a
/// "cannot verify" reason -- never a silent PASS.
#[test]
fn no_free_endpoint_probe_warns_not_silent_pass() {
    let mut context = ctx(
        Config::default(),
        Some(&current_version_stamp()),
        Vec::new(),
        Vec::new(),
    );
    context.probe_results = vec![("nofree".to_string(), ProbeOutcome::UnsupportedFreeProbe)];
    let findings = section_probe(&context);
    let f = find(&findings, "probe", "nofree");
    assert_eq!(
        f.status,
        Status::Warn,
        "unsupported probe must WARN, not silently pass"
    );
    assert!(f.remediation.is_some());
}

/// Exit code is order-independent with the probe section present: a probe
/// AuthFailed keeps the run nonzero regardless of provider ordering.
#[test]
fn probe_section_keeps_exit_deterministic_across_ordering() {
    let forward = {
        let mut c = ctx(
            Config::default(),
            Some(&current_version_stamp()),
            Vec::new(),
            Vec::new(),
        );
        c.probe_results = vec![
            ("alpha".to_string(), ProbeOutcome::Reachable),
            ("zeta".to_string(), ProbeOutcome::AuthFailed("x".into())),
        ];
        build_report(&c)
    };
    let reversed = {
        let mut c = ctx(
            Config::default(),
            Some(&current_version_stamp()),
            Vec::new(),
            Vec::new(),
        );
        c.probe_results = vec![
            ("zeta".to_string(), ProbeOutcome::AuthFailed("x".into())),
            ("alpha".to_string(), ProbeOutcome::Reachable),
        ];
        build_report(&c)
    };
    assert_eq!(
        forward.findings, reversed.findings,
        "probe ordering must not change the sorted findings"
    );
    assert_eq!(
        overall_exit(&forward.findings),
        overall_exit(&reversed.findings)
    );
    assert_ne!(
        overall_exit(&forward.findings),
        0,
        "a probe AuthFailed must keep the run nonzero"
    );
}

/// A computed would-trim panel is wired into `panels.would_trim` and
/// rendered in the human battery.
#[test]
fn would_trim_panel_populates_report_and_human_render() {
    let mut context = ctx(
        Config::default(),
        Some(&current_version_stamp()),
        Vec::new(),
        Vec::new(),
    );
    context.would_trim = Some(a_panel());
    let report = build_report(&context);
    assert_eq!(report.panels.would_trim, Some(a_panel()));
    let text = render_human(&report).join("\n");
    assert!(
        text.contains("would-trim"),
        "human battery must render the panel: {text}"
    );
    assert!(text.contains("5 reqs"), "panel counts must appear: {text}");
}

/// A no-data window yields `panels.would_trim = None` and the human battery
/// omits the would-trim block entirely.
#[test]
fn no_data_would_trim_is_none_and_omitted_from_human_render() {
    let context = ctx(
        Config::default(),
        Some(&current_version_stamp()),
        Vec::new(),
        Vec::new(),
    );
    let report = build_report(&context);
    assert_eq!(report.panels.would_trim, None);
    let text = render_human(&report).join("\n");
    assert!(
        !text.contains("would-trim"),
        "no panel -> no would-trim block: {text}"
    );
}

/// The would-trim panel appears under `panels.would_trim` in `--json`.
#[test]
fn would_trim_panel_serializes_under_panels_in_json() {
    let mut context = ctx(
        Config::default(),
        Some(&current_version_stamp()),
        Vec::new(),
        Vec::new(),
    );
    context.would_trim = Some(a_panel());
    let report = build_report(&context);
    let value: serde_json::Value = serde_json::to_value(&report).expect("serialize doctor report");
    let panel = &value["panels"]["would_trim"];
    assert_eq!(panel["candidate_requests"], serde_json::json!(5));
    assert_eq!(panel["would_trim_tokens"], serde_json::json!(42_000));
}

/// Narrow `path` to `mode`: the credential and secret loaders refuse a
/// group- or world-readable file on unix. Elsewhere there is no mode to set.
#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

#[cfg(not(unix))]
const fn set_mode(_path: &Path, _mode: u32) {}

fn snapshot_dir(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(cur) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&cur) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if let Ok(bytes) = std::fs::read(&path) {
                out.insert(path, bytes);
            }
        }
    }
    out
}

#[test]
fn full_run_leaves_config_dir_byte_identical() {
    crate::test_child::in_child(
        module_path!(),
        "full_run_leaves_config_dir_byte_identical",
        &[],
        |home| {
            crate::test_child::current_thread(async {
                let cfg_dir = home.join("routectl");
                std::fs::create_dir_all(&cfg_dir).unwrap();
                // The run reads the daemon's attention list at the configured
                // address; a socket bound but never listening, held for the
                // whole run, makes that read a refused dial no other process
                // can answer.
                let daemon = tokio::net::TcpSocket::new_v4().expect("socket");
                daemon
                    .bind("127.0.0.1:0".parse().expect("loopback addr"))
                    .expect("bind");
                let daemon_port = daemon.local_addr().expect("addr").port();
                let config_path = cfg_dir.join("config.toml");
                std::fs::write(
                    &config_path,
                    format!(
                        "{}[server]\nhost = \"127.0.0.1\"\nport = {daemon_port}\n",
                        current_version_stamp()
                    ),
                )
                .unwrap();

                // Seed a credentials file the store will read, at 0600 (the loader
                // refuses a world-readable credentials file). A doctor run must
                // leave it byte-identical.
                let creds_path = cfg_dir.join("credentials.json");
                std::fs::write(&creds_path, br#"{"schema_version":1,"providers":{}}"#).unwrap();
                set_mode(&creds_path, 0o600);

                let before = snapshot_dir(home);
                let code = run(&config_path, &[], false).await;
                let after = snapshot_dir(home);

                assert_eq!(
                    before, after,
                    "a doctor run must not mutate or create any file"
                );
                // v3 config, empty credentials store: no Fail -> exit 0.
                assert_eq!(code, 0);
                drop(daemon);
            });
        },
    );
}

#[tokio::test]
#[serial_test::serial]
async fn refused_version_config_is_not_stamped_and_reports_fail() {
    let previous = format!("version = {}\n", CURRENT_CONFIG_VERSION - 1);
    for (name, original, detail) in [
        (
            "previous version",
            previous.as_bytes(),
            format!(
                "config schema v{}, this binary expects v{CURRENT_CONFIG_VERSION}",
                CURRENT_CONFIG_VERSION - 1
            ),
        ),
        (
            "versionless",
            b"[server]\n".as_slice(),
            format!("config schema version missing, this binary expects v{CURRENT_CONFIG_VERSION}"),
        ),
    ] {
        // Arrange
        let tmp = tempfile::tempdir().unwrap();
        let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", tmp.path());
        let cfg_dir = tmp.path().join("routectl");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        let config_path = cfg_dir.join("config.toml");
        std::fs::write(&config_path, original).unwrap();

        // Act
        let context = gather_context(&config_path, &[], &crate::local_time::LocalZone::utc()).await;
        let report = build_report(&context);

        // Assert
        let after = std::fs::read(&config_path).unwrap();
        assert_eq!(
            after.as_slice(),
            original,
            "{name}: version preflight must not stamp the file"
        );
        let f = find(&report.findings, "version", "config schema");
        assert_eq!(f.status, Status::Fail, "{name}");
        assert_eq!(f.detail, detail, "{name}");
        assert_eq!(
            f.remediation.as_deref(),
            Some(CONFIG_VERSION_REMEDIATION),
            "{name}"
        );
        assert_ne!(overall_exit(&report.findings), 0, "{name}");
    }
}

#[tokio::test]
#[serial_test::serial]
async fn present_but_unparseable_config_yields_fail_end_to_end() {
    let tmp = tempfile::tempdir().unwrap();
    let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", tmp.path());
    let cfg_dir = tmp.path().join("routectl");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    let config_path = cfg_dir.join("config.toml");
    // Parseable `version` key, but an unknown field the typed load
    // (deny_unknown_fields) rejects -- the raw preflight passes yet the
    // config is broken.
    std::fs::write(
        &config_path,
        format!("version = {CURRENT_CONFIG_VERSION}\nbogus_key = true\n").as_bytes(),
    )
    .unwrap();

    let context = gather_context(&config_path, &[], &crate::local_time::LocalZone::utc()).await;
    let report = build_report(&context);

    let f = find(&report.findings, "version", "config schema");
    assert_eq!(
        f.status,
        Status::Fail,
        "a present-but-broken config must not report all-Pass"
    );
    assert_ne!(overall_exit(&report.findings), 0);
}

/// The alias-reaching config with its auth selector set, so the
/// advisory half of the validator suite is empty too. `Config::default()`
/// alone would not do: the config section's Pass is only meaningful on a
/// config that actually carries providers and models.
fn clean_config() -> Config {
    config_referencing_anthropic()
}

/// A valid config whose anthropic-api provider `provider_name` carries a
/// capability override the egress re-adds, so the shared validator suite
/// emits one advisory naming the provider and no error. Built from the
/// parsed shape so the name may hold bytes a TOML key cannot.
fn config_with_advisory(provider_name: &str) -> Config {
    let template: Config = toml::from_str(
        "[providers.p]\n\
         format = \"anthropic-messages\"\n\
         base_url = \"https://api.anthropic.com\"\n\
         credential = \"env://ANTHROPIC_API_KEY\"\n\
         auth = \"x-api-key\"\n\
         [models.sonnet]\n\
         provider = \"p\"\n\
         upstream = \"claude-sonnet-4-5\"\n\
         [aliases]\n\
         default = \"sonnet\"\n\
         [capability.overrides.p]\n\
         unsupported = [\"beta:structured-outputs-2025-12-15\"]\n",
    )
    .expect("advisory fixture parses");
    let mut cfg = template.clone();
    cfg.providers.clear();
    cfg.capability.overrides.clear();
    cfg.providers
        .insert(provider_name.to_string(), template.providers["p"].clone());
    cfg.capability.overrides.insert(
        provider_name.to_string(),
        template.capability.overrides["p"].clone(),
    );
    if let Some(model) = cfg.models.get_mut("sonnet") {
        model.provider = provider_name.to_string();
    }
    cfg
}

/// A config carrying the advisory half only must render one Warn finding per
/// warning and NOT the "passes the static validator suite" Pass, whose
/// message the advisory contradicts.
#[test]
fn validator_warnings_render_as_warn_findings_without_a_pass() {
    // Arrange: no errors, at least one warning.
    let cfg = config_with_advisory("anthropic");
    let report = crate::commands::config::validation_report(&cfg, None);
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert!(!report.warnings.is_empty(), "fixture must warn");
    let expected_warnings = report.warnings.len();
    let context = ctx(cfg, Some(&current_version_stamp()), Vec::new(), Vec::new());

    // Act
    let findings = section_config(&context);

    // Assert
    let validation: Vec<&Finding> = findings
        .iter()
        .filter(|f| f.section == "config" && f.name == "validation")
        .collect();
    assert_eq!(validation.len(), expected_warnings, "{validation:?}");
    for f in &validation {
        assert_eq!(f.status, Status::Warn);
        assert!(f.remediation.is_some(), "{f:?}");
    }
    assert!(
        !findings
            .iter()
            .any(|f| f.section == "config" && f.status == Status::Pass),
        "the validator Pass must not claim a clean suite alongside an advisory: {findings:?}"
    );
}

/// The doctor render shares `config check`'s ceiling, so a long-but-benign
/// advisory (the floor-override message runs past the 256-char log-field
/// budget) reaches the operator whole.
#[test]
fn a_long_validator_warning_renders_untruncated_in_the_finding_detail() {
    // Arrange: one advisory warning, longer than the 256-char log budget.
    let cfg = config_with_advisory("anthropic-seat-for-the-shared-review-workload-primary");
    let report = crate::commands::config::validation_report(&cfg, None);
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(report.warnings.len(), 1, "{:?}", report.warnings);
    let warning = report.warnings[0].clone();
    assert!(
        warning.chars().count() > 256,
        "fixture guard: warning must exceed the 256-char budget, got {}",
        warning.chars().count()
    );
    let context = ctx(cfg, Some(&current_version_stamp()), Vec::new(), Vec::new());

    // Act
    let findings = section_config(&context);

    // Assert
    let validation: Vec<&Finding> = findings
        .iter()
        .filter(|f| f.section == "config" && f.name == "validation")
        .collect();
    assert_eq!(validation.len(), 1, "{validation:?}");
    assert_eq!(validation[0].status, Status::Warn);
    assert_eq!(
        validation[0].detail, warning,
        "the doctor render must not truncate a legitimate advisory"
    );
}

/// A warnings-only config is exit-code-neutral: the WARN findings render and
/// the overall exit stays 0, so an advisory never turns a healthy doctor run
/// into a failing one.
#[test]
fn a_warnings_only_config_renders_warn_findings_and_exits_zero() {
    let context = ctx(
        config_with_advisory("anthropic"),
        Some(&current_version_stamp()),
        vec![("anthropic", LocalProbe::Present)],
        Vec::new(),
    );

    let report = build_report(&context);

    assert!(
        report
            .findings
            .iter()
            .any(|f| f.section == "config" && f.name == "validation" && f.status == Status::Warn),
        "expected a config validation Warn: {:?}",
        report.findings
    );
    assert!(
        report.findings.iter().all(|f| f.status != Status::Fail),
        "fixture must carry no Fail: {:?}",
        report.findings
    );
    assert_eq!(overall_exit(&report.findings), 0);
}

/// Errors do not suppress advisories: a config tripping both halves renders
/// every error as a Fail AND every warning as a Warn.
#[test]
fn errors_and_warnings_are_both_rendered() {
    let mut cfg = config_with_advisory("anthropic");
    cfg.models.insert(
        "ghost-bound".to_string(),
        ModelEntry::new("ghost", "claude-sonnet-4-5"),
    );
    let report = crate::commands::config::validation_report(&cfg, None);
    assert!(!report.errors.is_empty(), "fixture must error");
    assert!(!report.warnings.is_empty(), "fixture must warn");
    let (expected_fails, expected_warns) = (report.errors.len(), report.warnings.len());
    let context = ctx(cfg, Some(&current_version_stamp()), Vec::new(), Vec::new());

    let findings = section_config(&context);

    let validation: Vec<&Finding> = findings
        .iter()
        .filter(|f| f.section == "config" && f.name == "validation")
        .collect();
    assert_eq!(
        validation
            .iter()
            .filter(|f| f.status == Status::Fail)
            .count(),
        expected_fails,
        "{validation:?}"
    );
    assert_eq!(
        validation
            .iter()
            .filter(|f| f.status == Status::Warn)
            .count(),
        expected_warns,
        "{validation:?}"
    );
}

/// The Pass finding survives on a config tripping neither half -- the
/// positive control for the two negative gates above.
#[test]
fn clean_config_passes_validation() {
    let cfg = clean_config();
    let report = crate::commands::config::validation_report(&cfg, None);
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    let context = ctx(cfg, Some(&current_version_stamp()), Vec::new(), Vec::new());

    let findings = section_config(&context);

    let validation: Vec<&Finding> = findings
        .iter()
        .filter(|f| f.section == "config" && f.name == "validation")
        .collect();
    assert_eq!(validation.len(), 1, "{validation:?}");
    assert_eq!(validation[0].status, Status::Pass);
    assert!(validation[0].remediation.is_none());
}

/// A model pointing at a provider absent from `[providers]` is a semantic
/// validation error -> a Fail in the config section with remediation.
#[test]
fn semantic_validation_error_reports_fail() {
    let mut cfg = Config::default();
    cfg.models.insert(
        "sonnet".to_string(),
        ModelEntry::new("ghost", "claude-sonnet-4-5"),
    );
    let context = ctx(cfg, Some(&current_version_stamp()), Vec::new(), Vec::new());
    let findings = section_config(&context);
    let f = find(&findings, "config", "validation");
    assert_eq!(f.status, Status::Fail);
    assert!(f.remediation.is_some());
    assert!(
        f.detail.contains("ghost"),
        "expected the offending provider in the detail, got {:?}",
        f.detail
    );
}

/// A validator message embeds the operator-written table keys it names, so the
/// config battery's one render point control-char-filters the whole suite's
/// output: a key bearing a newline plus an ANSI sequence would otherwise forge
/// a fabricated PASS line in the human render.
#[test]
fn a_control_byte_bearing_config_key_cannot_forge_a_finding_line() {
    // Arrange: the hostile bytes arrive as a `[models]` provider value, which
    // the unknown-provider validator formats into its message verbatim.
    let mut cfg = Config::default();
    cfg.models.insert(
        "sonnet".to_string(),
        ModelEntry::new(
            "ghost\n  \u{1b}[32mPASS forged: all good",
            "claude-sonnet-4-5",
        ),
    );
    let context = ctx(cfg, Some(&current_version_stamp()), Vec::new(), Vec::new());

    // Act
    let findings = section_config(&context);

    // Assert
    let f = find(&findings, "config", "validation");
    assert_eq!(f.status, Status::Fail);
    assert!(!f.detail.contains('\n'), "{:?}", f.detail);
    assert!(!f.detail.contains('\u{1b}'), "{:?}", f.detail);
    assert!(
        f.detail.chars().all(|c| c.is_ascii_graphic() || c == ' '),
        "{:?}",
        f.detail
    );
}

/// The warning half runs through the SAME control-char filter as the error
/// half: a warning message embeds the operator-written provider name, so an
/// unsanitized advisory render would forge a fabricated finding line just as
/// an unsanitized error would.
#[test]
fn a_control_byte_bearing_config_key_cannot_forge_a_finding_line_through_a_warning() {
    // Arrange: a floor-override advisory, whose message formats the
    // provider name verbatim. No `:` in the name: an override key splits on
    // it into a provider and a model nickname.
    let cfg = config_with_advisory("claude\n  \u{1b}[32mPASS forged, all good");
    let context = ctx(cfg, Some(&current_version_stamp()), Vec::new(), Vec::new());

    // Act
    let findings = section_config(&context);

    // Assert
    let warnings: Vec<&Finding> = findings
        .iter()
        .filter(|f| f.section == "config" && f.name == "validation" && f.status == Status::Warn)
        .collect();
    assert!(!warnings.is_empty(), "{findings:?}");
    for f in &warnings {
        assert!(!f.detail.contains('\n'), "{:?}", f.detail);
        assert!(!f.detail.contains('\u{1b}'), "{:?}", f.detail);
        assert!(
            f.detail.chars().all(|c| c.is_ascii_graphic() || c == ' '),
            "{:?}",
            f.detail
        );
    }
    // Positive control: the sanitized detail still names the entry, so the
    // filter is not passing by emptying the message.
    assert!(
        warnings.iter().any(|f| f.detail.contains("claude")),
        "{warnings:?}"
    );
}

/// When the typed config load failed, the section must NOT run the
/// validator suite against the fallback `Config::default()` -- doing so
/// emits a spurious Pass that contradicts the Fail the version section
/// reports for the same broken file. It short-circuits to a single Warn
/// "validation skipped" finding, still appending the secret checks.
#[test]
fn config_load_error_short_circuits_to_warn_not_pass() {
    let cfg = config_referencing_anthropic();
    let secret_checks = gather_secret_checks(&cfg, Some(&[]), 1_000);
    assert!(
        !secret_checks.is_empty(),
        "fixture must produce at least one secret check"
    );
    let mut context = ctx(
        Config::default(),
        Some("bogus = \n"),
        Vec::new(),
        Vec::new(),
    );
    context.config_load_error = Some("config could not be loaded".to_string());
    context.secret_checks = secret_checks;

    let findings = section_config(&context);

    assert!(
        !findings
            .iter()
            .any(|f| f.section == "config" && f.name == "validation" && f.status == Status::Pass),
        "must not emit a spurious validation Pass against the default config: {findings:?}"
    );
    let validation = find(&findings, "config", "validation");
    assert_eq!(validation.status, Status::Warn);
    assert!(
        validation.detail.contains("skipped"),
        "expected a skipped-validation detail, got {:?}",
        validation.detail
    );
    assert!(validation.remediation.is_some());
    assert!(
        findings.iter().any(|f| f.name == "anthropic"),
        "secret checks must still be appended when validation is skipped: {findings:?}"
    );
}

/// An `oauth://` ref resolves by the stored seat it names: stored and
/// usable -> Pass; not stored -> Warn with a `routectl login` remediation.
/// The classification reads the seat snapshot only -- it never resolves the
/// token.
#[test]
fn oauth_secret_present_passes_missing_warns_with_login() {
    let cfg = config_referencing_anthropic();

    let stored = [("anthropic".to_string(), token_record(2_000))];
    let present = gather_secret_checks(&cfg, Some(&stored), 1_000);
    let f = secret_finding(&present[0]);
    assert_eq!(f.status, Status::Pass);
    assert!(f.remediation.is_none());

    let missing = gather_secret_checks(&cfg, Some(&[]), 1_000);
    let f = secret_finding(&missing[0]);
    assert_eq!(f.status, Status::Warn);
    assert!(
        f.remediation
            .as_deref()
            .unwrap()
            .contains("routectl login anthropic"),
        "expected a login remediation, got {:?}",
        f.remediation
    );
}

/// A missing `oauth://<provider>#<label>` ref's remediation logs in that
/// labeled seat, not the default one.
#[test]
fn a_missing_labeled_oauth_ref_names_the_labeled_login() {
    // Arrange
    let cfg: Config = toml::from_str(
        "version = 3\n\
         [providers.alpha-a]\n\
         format = \"anthropic-messages\"\n\
         base_url = \"https://api.anthropic.com\"\n\
         credential = \"oauth://anthropic#seat-a\"\n\
         auth = \"bearer\"\n",
    )
    .expect("labeled fixture parses");

    // Act
    let checks = gather_secret_checks(&cfg, Some(&[]), 1_000);
    let finding = secret_finding(&checks[0]);

    // Assert
    assert_eq!(
        finding.remediation.as_deref(),
        Some("run `routectl login anthropic --label seat-a`")
    );
}

/// The login remediation shows a plain label bare and single-quotes any other,
/// so the command pastes into a shell as written. A label holding a character
/// with no exact printable form gets no command, only the sentence naming
/// the label, and one holding a backtick, which would end the backtick quote
/// around the command, gets no command and a sentence naming no cause.
///
/// Mutation check: make `shell_word` return its input unchanged -> the
/// space row goes red; make `oauth_login_command` ignore exactness -> the
/// invisible-character rows go red; drop the backtick check -> the backtick
/// rows go red.
#[test]
fn a_labeled_login_remediation_is_the_exact_command_or_none() {
    let rows = [
        ("plain", "seat-a.1_b", Ok("seat-a.1_b")),
        ("space", "seat a", Ok("'seat a'")),
        ("single quote", "seat'a", Ok("'seat'\\''a'")),
        ("redirect", "seat>a", Ok("'seat>a'")),
        ("U+200B", "seat\u{200b}a", Err(NO_EXACT_LOGIN_COMMAND)),
        (
            "U+200D",
            "\u{1f469}\u{200d}\u{1f4bb}",
            Err(NO_EXACT_LOGIN_COMMAND),
        ),
        ("U+FE0F", "\u{2764}\u{fe0f}", Err(NO_EXACT_LOGIN_COMMAND)),
        ("two backticks", "a`x`b", Err(NO_EXACT_COMMAND)),
        ("one backtick", "a`b", Err(NO_EXACT_COMMAND)),
    ];
    for (name, label, shown) in rows {
        // Arrange
        let cfg: Config = toml::from_str(&format!(
            "version = 3\n\
             [providers.alpha-a]\n\
             format = \"anthropic-messages\"\n\
             base_url = \"https://api.anthropic.com\"\n\
             credential = \"oauth://anthropic#{label}\"\n\
             auth = \"bearer\"\n",
        ))
        .unwrap_or_else(|e| panic!("{name}: fixture parses: {e}"));

        // Act
        let checks = gather_secret_checks(&cfg, Some(&[]), 1_000);
        let finding = secret_finding(&checks[0]);

        // Assert
        let expected = shown.map_or_else(str::to_string, |shown| {
            format!("run `routectl login anthropic --label {shown}`")
        });
        assert_eq!(
            finding.remediation.as_deref(),
            Some(expected.as_str()),
            "{name}"
        );
    }
}

/// A seat named by an entry's `account_id_ref`, beside a credential that is
/// not an `oauth://` ref, gets the label sentence when its label has no
/// exact printable form: the sentence names the entry's `oauth://`
/// reference, which is where that label is written, not its `credential`.
///
/// Mutation check: drop `account_id_ref` from `ProviderEntry::secret_uris`
/// -> no finding reaches the seat and the row goes red.
#[test]
fn a_label_in_account_id_ref_gets_the_label_sentence() {
    // Arrange
    let cfg: Config = toml::from_str(
        "version = 3\n\
         [providers.codex-work]\n\
         format = \"openai-responses\"\n\
         base_url = \"https://chatgpt.com/backend-api/codex\"\n\
         credential = \"env://CODEX_JWT\"\n\
         auth = \"bearer\"\n\
         account_id_ref = \"oauth://codex#wo\u{200b}rk\"\n",
    )
    .expect("fixture parses");

    // Act
    let checks = gather_secret_checks(&cfg, Some(&[]), 1_000);
    let oauth_check = checks
        .iter()
        .find(|check| check.scheme == "oauth://")
        .unwrap_or_else(|| panic!("no oauth:// check among {} checks", checks.len()));
    let finding = secret_finding(oauth_check);

    // Assert
    assert_eq!(finding.remediation.as_deref(), Some(NO_EXACT_LOGIN_COMMAND));
    assert!(
        NO_EXACT_LOGIN_COMMAND.contains("oauth:// reference"),
        "{NO_EXACT_LOGIN_COMMAND}"
    );
}

/// An `oauth://` ref whose stored seat is expired with no refresh token is a
/// Warn carrying a `routectl login` remediation.
#[test]
fn oauth_secret_expired_warns_with_login() {
    let cfg = config_referencing_anthropic();
    let stored = [("anthropic".to_string(), token_record_no_refresh(500))];
    let checks = gather_secret_checks(&cfg, Some(&stored), 1_000);
    let f = secret_finding(&checks[0]);
    assert_eq!(f.status, Status::Warn);
    assert!(
        f.remediation
            .as_deref()
            .unwrap()
            .contains("routectl login anthropic"),
        "expected a login remediation, got {:?}",
        f.remediation
    );
}

/// A `file://` ref that exists but is not a readable regular file (here a
/// directory) is a Warn that names the scheme, never the path.
#[test]
fn unreadable_file_ref_warns_without_leaking_path() {
    let tmp = tempfile::tempdir().unwrap();
    let mut cfg = Config::default();
    cfg.providers.insert(
        "compat".to_string(),
        ProviderEntry::openai_compat(
            "https://example.test/v1",
            format!("file://{}", tmp.path().display()),
        ),
    );
    let checks = gather_secret_checks(&cfg, None, 1_000);
    let f = secret_finding(&checks[0]);
    assert_eq!(f.status, Status::Warn);
    assert!(f.remediation.is_some());
    assert!(
        f.detail.contains("file://") && !f.detail.contains(&tmp.path().display().to_string()),
        "detail must name the scheme, never the path: {:?}",
        f.detail
    );
}

/// An `env://` ref that resolves is a Pass; an unset one is a Warn that
/// names the scheme -- never the variable name or value.
#[test]
#[serial_test::serial]
fn env_ref_resolves_passes_unset_warns_without_leaking_name() {
    let mut cfg = Config::default();
    cfg.providers.insert(
        "compat".to_string(),
        ProviderEntry::openai_compat("https://example.test/v1", "env://ROUTECTL_DOCTOR_TEST_KEY"),
    );

    {
        let _var = ScopedEnv::set("ROUTECTL_DOCTOR_TEST_KEY", "sk-secret-value");
        let checks = gather_secret_checks(&cfg, None, 1_000);
        let f = secret_finding(&checks[0]);
        assert_eq!(f.status, Status::Pass);
    }

    // The guard above restored the variable to its prior (unset) state on
    // drop, so the ref no longer resolves here.
    let checks = gather_secret_checks(&cfg, None, 1_000);
    let f = secret_finding(&checks[0]);
    assert_eq!(f.status, Status::Warn);
    assert!(f.remediation.is_some());
    assert!(
        f.detail.contains("env://") && !f.detail.contains("ROUTECTL_DOCTOR_TEST_KEY"),
        "detail must name the scheme, never the variable: {:?}",
        f.detail
    );
}

/// A missing `file://` secret path is a Warn that names the scheme, not
/// the path (a full `file://` ref string must never reach a finding).
#[test]
fn missing_file_ref_warns_without_leaking_path() {
    let secret_path = "/nonexistent/routectl-doctor-secret-marker";
    let mut cfg = Config::default();
    cfg.providers.insert(
        "compat".to_string(),
        ProviderEntry::openai_compat("https://example.test/v1", format!("file://{secret_path}")),
    );
    let checks = gather_secret_checks(&cfg, None, 1_000);
    let f = secret_finding(&checks[0]);
    assert_eq!(f.status, Status::Warn);
    assert!(f.remediation.is_some());
    assert!(
        f.detail.contains("file://") && !f.detail.contains("routectl-doctor-secret-marker"),
        "detail must name the scheme, never the path: {:?}",
        f.detail
    );
}

/// No secret value or full ref string reaches any config-section message,
/// across the redacting (`literal:`) and pointer (`file://`) schemes.
#[test]
fn config_findings_never_leak_secret_material() {
    let mut cfg = Config::default();
    cfg.providers.insert(
        "compat".to_string(),
        ProviderEntry::openai_compat("https://example.test/v1", "literal:hunter2-do-not-leak"),
    );
    cfg.providers.insert(
        "compat-file".to_string(),
        ProviderEntry::openai_compat(
            "https://example.test/v1",
            "file:///nonexistent/leaky-secret-path",
        ),
    );
    let mut context = ctx(
        cfg.clone(),
        Some(&current_version_stamp()),
        Vec::new(),
        Vec::new(),
    );
    context.secret_checks = gather_secret_checks(&cfg, None, 1_000);
    let findings = section_config(&context);
    let blob = findings
        .iter()
        .map(|f| format!("{} {}", f.detail, f.remediation.clone().unwrap_or_default()))
        .collect::<Vec<_>>()
        .join(" ");
    assert!(!blob.contains("hunter2"), "leaked literal value: {blob}");
    assert!(
        !blob.contains("leaky-secret-path"),
        "leaked file path: {blob}"
    );
}

/// A managed secret file no provider references surfaces as a Warn and is
/// NOT deleted -- the scan is a read-only directory diff.
#[test]
#[serial_test::serial]
fn orphan_managed_secret_warns_and_is_not_deleted() {
    let tmp = tempfile::tempdir().unwrap();
    let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", tmp.path());
    let secret_dir = tmp.path().join("routectl").join("secrets");
    std::fs::create_dir_all(&secret_dir).unwrap();
    set_mode(&secret_dir, 0o700);
    let orphan = secret_dir.join("stranded-key");
    std::fs::write(&orphan, b"secret-bytes").unwrap();
    set_mode(&orphan, 0o600);

    let orphans = gather_orphan_secrets(&Config::default());
    assert_eq!(orphans, vec!["stranded-key".to_string()]);

    let mut context = ctx(
        Config::default(),
        Some(&current_version_stamp()),
        Vec::new(),
        Vec::new(),
    );
    context.orphan_secrets = orphans;
    let findings = section_secret_orphans(&context);
    let f = find(&findings, "secrets", "stranded-key");
    assert_eq!(f.status, Status::Warn);
    assert!(f.remediation.is_some());
    assert!(
        orphan.exists(),
        "the orphan scan must never delete a stored secret"
    );
}

/// A file referenced by a `file://` provider ref is not an orphan.
#[test]
#[serial_test::serial]
fn referenced_managed_secret_is_not_an_orphan() {
    let tmp = tempfile::tempdir().unwrap();
    let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", tmp.path());
    let secret_dir = tmp.path().join("routectl").join("secrets");
    std::fs::create_dir_all(&secret_dir).unwrap();
    set_mode(&secret_dir, 0o700);
    let used = secret_dir.join("used-key");
    std::fs::write(&used, b"secret-bytes").unwrap();
    set_mode(&used, 0o600);

    let mut cfg = Config::default();
    cfg.providers.insert(
        "compat".to_string(),
        ProviderEntry::openai_compat(
            "https://example.test/v1",
            format!("file://{}", used.display()),
        ),
    );
    assert!(gather_orphan_secrets(&cfg).is_empty());
}

/// The DEFAULT seat a bare `oauth://<provider>` ref names is NOT an orphan.
/// Schema version 4 scoped a bare ref to exactly that seat.
#[test]
fn referenced_default_oauth_seat_is_not_an_orphan() {
    let cfg = config_referencing_anthropic();
    let seats = vec![("anthropic".to_string(), token_record(9_000))];

    assert!(gather_orphan_seats(&cfg, &seats).is_empty());
}

/// A LABELLED seat no ref names is an orphan even though a bare-ref entry for
/// its family exists: schema version 4 retired the bare-ref-covers-every-seat
/// reading, so the bare ref vouches for the default seat alone. This is the
/// verdict the pool world flips -- under the old rule the labelled seat read
/// as covered.
#[test]
fn a_labelled_seat_is_an_orphan_despite_a_bare_ref_for_its_family() {
    let cfg = config_referencing_anthropic();
    let seats = vec![
        ("anthropic".to_string(), token_record(9_000)),
        ("anthropic#seat-b".to_string(), token_record(9_000)),
    ];

    assert_eq!(
        gather_orphan_seats(&cfg, &seats),
        vec!["anthropic#seat-b".to_string()],
        "a bare ref covers the default seat only"
    );
}

/// The migrated shape: one account entry per stored seat, grouped by a pool.
/// Every labelled seat is then covered by its own member's pinned ref, so no
/// seat of a migrated provider is reported orphaned.
#[test]
fn no_seat_of_a_migrated_pooled_provider_is_an_orphan() {
    let cfg: Config = toml::from_str(
        "version = 3\n\
         [providers.anthropic]\n\
         format = \"anthropic-messages\"\n\
         base_url = \"https://api.anthropic.com\"\n\
         credential = \"oauth://anthropic\"\n\
         auth = \"bearer\"\n\
         [providers.anthropic-seat-b]\n\
         format = \"anthropic-messages\"\n\
         base_url = \"https://api.anthropic.com\"\n\
         credential = \"oauth://anthropic#seat-b\"\n\
         auth = \"bearer\"\n\
         [pools.anthropic-pool]\n\
         members = [\"anthropic\", \"anthropic-seat-b\"]\n",
    )
    .expect("pooled fixture parses");
    let seats = vec![
        ("anthropic".to_string(), token_record(9_000)),
        ("anthropic#seat-b".to_string(), token_record(9_000)),
    ];

    assert!(
        gather_orphan_seats(&cfg, &seats).is_empty(),
        "pool membership covers every labelled seat its members name"
    );
}

/// A stored seat no provider entry references surfaces as a Warn naming the
/// seat, and the scan neither refreshes nor removes the credential.
#[test]
fn unreferenced_oauth_seat_warns_by_name() {
    let cfg = config_referencing_anthropic();
    let seats = vec![
        ("anthropic".to_string(), token_record(9_000)),
        ("codex".to_string(), token_record(9_000)),
    ];

    let orphans = gather_orphan_seats(&cfg, &seats);
    assert_eq!(orphans, vec!["codex".to_string()]);

    let mut context = ctx(cfg, Some(&current_version_stamp()), Vec::new(), seats);
    context.orphan_seats = orphans;
    let findings = section_seat_orphans(&context);
    let f = find(&findings, "seats", "codex");
    assert_eq!(f.status, Status::Warn);
    assert_eq!(
        f.detail,
        "seat `codex` has stored credentials but no provider entry uses it"
    );
    assert!(f.remediation.is_some());
    // Advisory only: an orphan seat never flips the exit code.
    assert_eq!(overall_exit(&findings), 0);
}

/// A LABELLED ref pins exactly one seat: it does not cover the provider's
/// default seat, which is reported as the orphan it is.
#[test]
fn labelled_ref_does_not_cover_the_default_seat() {
    let mut cfg = Config::default();
    cfg.providers.insert(
        "anthropic".to_string(),
        ProviderEntry::anthropic_api("oauth://anthropic#seat-b"),
    );
    let seats = vec![
        ("anthropic".to_string(), token_record(9_000)),
        ("anthropic#seat-b".to_string(), token_record(9_000)),
    ];

    assert_eq!(
        gather_orphan_seats(&cfg, &seats),
        vec!["anthropic".to_string()],
        "the default seat is not covered by a label-pinned ref"
    );
}

/// The converse: a ref pinning one label leaves a DIFFERENT stored label an
/// orphan -- sibling labels are distinct seats, never interchangeable.
#[test]
fn labelled_ref_does_not_cover_a_sibling_label() {
    let mut cfg = Config::default();
    cfg.providers.insert(
        "anthropic".to_string(),
        ProviderEntry::anthropic_api("oauth://anthropic#seat-b"),
    );
    let seats = vec![
        ("anthropic#seat-a".to_string(), token_record(9_000)),
        ("anthropic#seat-b".to_string(), token_record(9_000)),
    ];

    assert_eq!(
        gather_orphan_seats(&cfg, &seats),
        vec!["anthropic#seat-a".to_string()],
        "a sibling label is a distinct seat"
    );
}

/// The orphan-seat remediation targets EXACTLY the reported seat: a labelled
/// seat's logout hint carries `--label`, or the bare form would remove the
/// default seat and leave the orphan in place.
#[test]
fn labelled_orphan_remediation_carries_the_label() {
    let mut context = ctx(
        Config::default(),
        Some(&current_version_stamp()),
        Vec::new(),
        Vec::new(),
    );
    context.orphan_seats = vec!["anthropic#seat-a".to_string(), "codex".to_string()];
    let findings = section_seat_orphans(&context);

    let labelled = find(&findings, "seats", "anthropic#seat-a")
        .remediation
        .clone()
        .expect("labelled orphan carries a remediation");
    assert!(
        labelled.contains("routectl logout anthropic --label seat-a"),
        "labelled logout hint must pin the label: {labelled}"
    );
    let default = find(&findings, "seats", "codex")
        .remediation
        .clone()
        .expect("default orphan carries a remediation");
    assert!(
        default.contains("routectl logout codex"),
        "default logout hint must name the provider: {default}"
    );
    assert!(
        !default.contains("--label"),
        "the default seat takes no label: {default}"
    );
}

/// The orphan-seat `logout` hint pastes as one command naming exactly that
/// seat: the label is one shell word, quoted when the shell would split it.
/// A seat whose provider or label holds a character with no exact printable
/// form gets no command at all, only a sentence saying so, and so does one
/// whose command holds a backtick, which would end the backtick quote around
/// it. The sentence names the label as the cause only when the label is.
///
/// Mutation check: put back `shell_word(&safe(label))` in the logout hint ->
/// the invisible-character label rows go red; drop the backtick check -> the
/// backtick rows go red.
#[test]
fn orphan_seat_logout_hint_is_the_exact_command_or_none() {
    const LABEL: Result<&str, &str> = Err(NO_EXACT_LOGOUT_COMMAND_UNUSED_SEAT);
    const OTHER: Result<&str, &str> = Err(NO_EXACT_LOGOUT_COMMAND_UNUSED_SEAT_OTHER);
    let rows: &[(&str, &str, Result<&str, &str>)] = &[
        ("default seat", "codex", Ok("routectl logout codex")),
        (
            "plain label",
            "anthropic#seat-a",
            Ok("routectl logout anthropic --label seat-a"),
        ),
        (
            "label with a space",
            "anthropic#my seat",
            Ok("routectl logout anthropic --label 'my seat'"),
        ),
        (
            "label with a single quote and a space",
            "anthropic#bob's seat",
            Ok("routectl logout anthropic --label 'bob'\\''s seat'"),
        ),
        (
            "label with a colon",
            "anthropic#work:eu",
            Ok("routectl logout anthropic --label 'work:eu'"),
        ),
        ("label with U+200B", "anthropic#work\u{200b}", LABEL),
        (
            "label with U+200D",
            "anthropic#\u{1f469}\u{200d}\u{1f4bb}",
            LABEL,
        ),
        ("label with U+FE0F", "anthropic#\u{2764}\u{fe0f}", LABEL),
        ("label of only U+200B", "anthropic#\u{200b}", LABEL),
        ("provider with U+200B", "anthro\u{200b}pic", OTHER),
        (
            "provider with U+200B, plain label",
            "anthro\u{200b}pic#work",
            OTHER,
        ),
        ("label with two backticks", "anthropic#a`x`b", OTHER),
        ("label with one backtick", "anthropic#a`b", OTHER),
    ];
    for (row, seat, command) in rows {
        // Arrange
        let mut context = ctx(
            Config::default(),
            Some(&current_version_stamp()),
            Vec::new(),
            Vec::new(),
        );
        context.orphan_seats = vec![(*seat).to_string()];

        // Act
        let findings = section_seat_orphans(&context);

        // Assert
        assert_eq!(findings.len(), 1, "row `{row}`: {findings:?}");
        let expected = command.map_or_else(
            |sentence| sentence.to_string(),
            |command| {
                format!(
                    "reference this seat from a provider `credential` or run \
                     `{command}` to remove it"
                )
            },
        );
        assert_eq!(
            findings[0].remediation.as_deref(),
            Some(expected.as_str()),
            "row `{row}`"
        );
    }
}

/// A seat label is operator-written (`login --label`), so neither the orphan
/// finding nor its copy-pasteable `logout` remediation may carry control bytes:
/// a label embedding a newline plus an ANSI sequence would otherwise forge a
/// fabricated finding line in the doctor human render.
#[test]
fn a_control_byte_bearing_orphan_seat_label_cannot_forge_a_finding_line() {
    // Arrange
    let hostile = "anthropic#a\n  \u{1b}[32mPASS forged: all good";
    let mut context = ctx(
        Config::default(),
        Some(&current_version_stamp()),
        Vec::new(),
        Vec::new(),
    );
    context.orphan_seats = vec![hostile.to_string()];

    // Act
    let findings = section_seat_orphans(&context);

    // Assert
    assert_eq!(findings.len(), 1, "{findings:?}");
    let f = &findings[0];
    let remediation = f.remediation.as_deref().expect("orphan carries a fix");
    for text in [f.name.as_str(), f.detail.as_str(), remediation] {
        assert!(!text.contains('\n'), "{text}");
        assert!(!text.contains('\u{1b}'), "{text}");
        assert!(
            text.chars().all(|c| c.is_ascii_graphic() || c == ' '),
            "{text}"
        );
    }
}

/// Same treatment on the auth section, which names every stored seat key: a
/// hostile label reaches `Finding::name` there and, for an expired seat, the
/// `login` remediation too.
#[test]
fn a_control_byte_bearing_seat_label_cannot_forge_an_auth_finding_line() {
    // Arrange: one usable seat and one expired seat, both hostile-labelled, so
    // both arms of the auth finding are covered.
    let hostile_live = "anthropic#live\n  \u{1b}[32mPASS forged: all good";
    let hostile_expired = "anthropic#dead\n  \u{1b}[31mPASS forged: all good";
    let context = ctx(
        Config::default(),
        Some(&current_version_stamp()),
        Vec::new(),
        vec![
            (hostile_live.to_string(), token_record(9_000)),
            (hostile_expired.to_string(), token_record_no_refresh(1)),
        ],
    );

    // Act
    let findings = section_auth(&context);

    // Assert
    assert_eq!(findings.len(), 2, "{findings:?}");
    for f in &findings {
        let texts = [f.name.as_str(), f.detail.as_str()];
        for text in texts.iter().copied().chain(f.remediation.as_deref()) {
            assert!(!text.contains('\n'), "{text}");
            assert!(!text.contains('\u{1b}'), "{text}");
            assert!(
                text.chars().all(|c| c.is_ascii_graphic() || c == ' '),
                "{text}"
            );
        }
    }
}

/// No token material, refresh token, or account identity from a stored seat
/// reaches the rendered report through the orphan-seat section -- on either
/// the human or the JSON surface.
#[test]
fn orphan_seat_report_never_leaks_token_material() {
    const ACCESS: &str = "at-FAKE-SEAT-LEAK-ACCESS";
    const REFRESH: &str = "rt-FAKE-SEAT-LEAK-REFRESH";
    const EMAIL: &str = "leaky@example.invalid";

    let leaky: TokenRecord = serde_json::from_value(serde_json::json!({
        "access_token": ACCESS,
        "refresh_token": REFRESH,
        "token_type": "Bearer",
        "expires_at_unix": 9_000,
        "scopes": ["user:inference"],
        "account": { "email": EMAIL, "account_id": "acct-leak" },
        "obtained_at_unix": 0,
    }))
    .expect("valid TokenRecord json");

    let seats = vec![("codex".to_string(), leaky)];
    let orphans = gather_orphan_seats(&Config::default(), &seats);
    assert_eq!(orphans, vec!["codex".to_string()]);

    let mut context = ctx(
        Config::default(),
        Some(&current_version_stamp()),
        Vec::new(),
        seats.clone(),
    );
    context.orphan_seats = orphans;
    let report = build_report(&context);
    assert_eq!(
        find(&report.findings, "seats", "codex").status,
        Status::Warn
    );

    let human = render_human(&report).join("\n");
    let json = serde_json::to_string(&report).expect("report serializes");
    for surface in [&human, &json] {
        assert!(!surface.contains(ACCESS), "access token leaked: {surface}");
        assert!(
            !surface.contains(REFRESH),
            "refresh token leaked: {surface}"
        );
        assert!(!surface.contains(EMAIL), "account email leaked: {surface}");
        assert!(
            !surface.contains("acct-leak"),
            "account id leaked: {surface}"
        );
        assert!(
            !surface.contains("credentials.json"),
            "a storage path leaked: {surface}"
        );
    }
}

/// The orphan-seat section is wired into BOTH the CLI battery and the
/// offline status doctor, so an orphan is reported on either surface.
#[test]
fn seats_section_is_in_both_section_lists() {
    assert!(
        SECTIONS.iter().any(|(k, _)| *k == "seats"),
        "seats must be in SECTIONS (CLI doctor)"
    );
    assert!(
        NO_NETWORK_SECTIONS.iter().any(|(k, _)| *k == "seats"),
        "seats must be in NO_NETWORK_SECTIONS (offline status doctor)"
    );
}

/// A config with two provider entries reaching the same oauth provider: one
/// bare default-seat ref and one label-pinned ref, neither claimed by a pool.
fn config_with_pool_and_pinned_refs() -> Config {
    let mut cfg = Config::default();
    cfg.providers.insert(
        "anthropic".to_string(),
        ProviderEntry::anthropic_api("oauth://anthropic"),
    );
    cfg.providers.insert(
        "anthropic-work".to_string(),
        ProviderEntry::anthropic_api("oauth://anthropic#work"),
    );
    cfg
}

/// A two-account pool over the same two entries -- the explicit multi-seat
/// shape.
fn config_with_a_named_pool() -> Config {
    toml::from_str(
        "version = 3\n\
         [providers.anthropic]\n\
         format = \"anthropic-messages\"\n\
         base_url = \"https://api.anthropic.com\"\n\
         credential = \"oauth://anthropic\"\n\
         auth = \"bearer\"\n\
         [providers.anthropic-work]\n\
         format = \"anthropic-messages\"\n\
         base_url = \"https://api.anthropic.com\"\n\
         credential = \"oauth://anthropic#work\"\n\
         auth = \"bearer\"\n\
         [pools.anthropic-pool]\n\
         members = [\"anthropic\", \"anthropic-work\"]\n\
         seat_selection = \"fill-first\"\n\
         accepts_new_logins = true\n",
    )
    .expect("pooled fixture parses")
}

/// Standalone ref rows stay purely informational: every finding is Pass with
/// no remediation, for BOTH a bare default-seat ref and a label-pinned ref,
/// and they cannot move the overall exit code.
#[test]
fn standalone_seat_ref_findings_are_pass_without_remediation_and_never_move_the_exit() {
    // Arrange
    let context = ctx(
        config_with_pool_and_pinned_refs(),
        Some(&current_version_stamp()),
        Vec::new(),
        vec![
            ("anthropic".to_string(), token_record(9_000)),
            ("anthropic#work".to_string(), token_record(9_000)),
        ],
    );

    // Act
    let pools = section_seat_pools(&context);
    let report = build_report(&context);
    let without_pools: Vec<Finding> = report
        .findings
        .iter()
        .filter(|f| f.section != "pools")
        .cloned()
        .collect();

    // Assert
    assert_eq!(pools.len(), 2, "one finding per oauth ref: {pools:?}");
    for f in &pools {
        assert_eq!(f.status, Status::Pass, "{f:?}");
        assert!(f.remediation.is_none(), "{f:?}");
    }
    assert!(
        find(&report.findings, "pools", "anthropic")
            .detail
            .contains("pins the default seat"),
        "{:?}",
        find(&report.findings, "pools", "anthropic")
    );
    assert!(
        find(&report.findings, "pools", "anthropic-work")
            .detail
            .contains("pins 1 seat"),
        "{:?}",
        find(&report.findings, "pools", "anthropic-work")
    );
    assert_eq!(
        overall_exit(&report.findings),
        overall_exit(&without_pools),
        "standalone ref findings must not change the exit code"
    );
}

/// A named pool renders as ONE finding carrying its members, their seats, the
/// strategy, and the growth marker -- and its members are not repeated as
/// standalone rows.
#[test]
fn a_named_pool_renders_one_finding_with_members_strategy_and_growth_marker() {
    // Arrange
    let context = ctx(
        config_with_a_named_pool(),
        Some(&current_version_stamp()),
        Vec::new(),
        vec![
            ("anthropic".to_string(), token_record(9_000)),
            ("anthropic#work".to_string(), token_record(9_000)),
        ],
    );

    // Act
    let pools = section_seat_pools(&context);

    // Assert
    assert_eq!(pools.len(), 1, "the pool absorbs both members: {pools:?}");
    let pool = find(&pools, "pools", "anthropic-pool");
    assert_eq!(pool.status, Status::Pass);
    assert!(pool.remediation.is_none(), "{pool:?}");
    assert_eq!(
        pool.detail,
        "pool `anthropic-pool` has 2 members (anthropic=default, anthropic-work=work); \
         seat_selection fill-first; accepts new logins: yes"
    );
}

/// A pool one member of which has no stored credential is a Warn naming that
/// member; a pool no member of which has one is a Fail, because every model
/// naming it is unroutable.
#[test]
fn a_pool_missing_credentials_warns_and_a_pool_with_none_fails() {
    // Arrange
    let degraded_ctx = ctx(
        config_with_a_named_pool(),
        Some(&current_version_stamp()),
        Vec::new(),
        vec![("anthropic".to_string(), token_record(9_000))],
    );
    let unusable_ctx = ctx(
        config_with_a_named_pool(),
        Some(&current_version_stamp()),
        Vec::new(),
        Vec::new(),
    );

    // Act
    let degraded = find(
        &section_seat_pools(&degraded_ctx),
        "pools",
        "anthropic-pool",
    )
    .clone();
    let unusable = find(
        &section_seat_pools(&unusable_ctx),
        "pools",
        "anthropic-pool",
    )
    .clone();

    // Assert
    assert_eq!(degraded.status, Status::Warn);
    assert!(
        degraded
            .detail
            .ends_with("; no stored credential for anthropic-work"),
        "{degraded:?}"
    );
    assert!(degraded.remediation.is_some(), "{degraded:?}");
    assert_eq!(unusable.status, Status::Fail);
    assert!(
        unusable
            .detail
            .ends_with("; no member has a stored credential"),
        "{unusable:?}"
    );
    assert!(unusable.remediation.is_some(), "{unusable:?}");
}

/// A pool's remediations name the login command and the local refusal a
/// request meets, never the retired omission wording.
#[test]
fn pool_remediations_name_the_login_and_never_the_omission_wording() {
    // Arrange
    let degraded_ctx = ctx(
        config_with_a_named_pool(),
        Some(&current_version_stamp()),
        Vec::new(),
        vec![("anthropic".to_string(), token_record(9_000))],
    );
    let unusable_ctx = ctx(
        config_with_a_named_pool(),
        Some(&current_version_stamp()),
        Vec::new(),
        Vec::new(),
    );

    // Act
    let rows = [
        ("degraded", section_seat_pools(&degraded_ctx)),
        ("unusable", section_seat_pools(&unusable_ctx)),
    ];

    // Assert
    for (name, findings) in &rows {
        let remediation = find(findings, "pools", "anthropic-pool")
            .remediation
            .clone()
            .unwrap_or_else(|| panic!("{name} pool carries a remediation"));
        assert!(
            remediation.contains("routectl login"),
            "{name}: {remediation}"
        );
        for retired in ["omitted", "unroutable"] {
            assert!(!remediation.contains(retired), "{name}: {remediation}");
        }
    }
    let unusable = find(&rows[1].1, "pools", "anthropic-pool");
    assert!(
        unusable
            .remediation
            .as_deref()
            .is_some_and(|r| r.contains("credential_unusable")),
        "{unusable:?}"
    );
}

/// An unreadable credential store still renders the rows, with presence
/// unknown and the strategy retained -- and claims neither Warn nor Fail. The
/// store Fail stays the auth section's alone.
#[test]
fn seat_pool_findings_stay_pass_with_unknown_presence_when_the_store_is_unreadable() {
    // Arrange
    let config: Config = toml::from_str(
        "version = 3\n\
         [providers.anthropic]\n\
         format = \"anthropic-messages\"\n\
         base_url = \"https://api.anthropic.com\"\n\
         credential = \"oauth://anthropic\"\n\
         auth = \"bearer\"\n\
         [providers.anthropic-work]\n\
         format = \"anthropic-messages\"\n\
         base_url = \"https://api.anthropic.com\"\n\
         credential = \"oauth://anthropic#work\"\n\
         auth = \"bearer\"\n\
         [pools.anthropic-pool]\n\
         members = [\"anthropic\"]\n\
         seat_selection = \"fill-first\"\n",
    )
    .expect("fixture config parses");
    let mut context = ctx(
        config,
        Some(&current_version_stamp()),
        Vec::new(),
        Vec::new(),
    );
    context.auth_store_error = Some("oauth credentials store could not be opened".to_string());

    // Act
    let pools = section_seat_pools(&context);

    // Assert
    for f in &pools {
        assert_eq!(f.status, Status::Pass, "{f:?}");
        assert!(f.remediation.is_none(), "{f:?}");
    }
    let pool = find(&pools, "pools", "anthropic-pool");
    assert!(
        pool.detail.contains("seat_selection fill-first"),
        "an unknown presence answer must still render the configured strategy: {pool:?}"
    );
    assert!(
        pool.detail
            .ends_with("; member credential presence unknown (credential store unavailable)"),
        "{pool:?}"
    );
    let standalone = find(&pools, "pools", "anthropic-work");
    assert!(
        standalone
            .detail
            .contains("store presence unknown - credential store unavailable"),
        "{standalone:?}"
    );
}

/// The pool section is wired into BOTH the CLI battery and the offline status
/// doctor, and the human render carries its title.
#[test]
fn pools_section_is_in_both_section_lists_and_renders_its_title() {
    // Arrange / Act / Assert
    assert!(
        SECTIONS.iter().any(|(k, _)| *k == "pools"),
        "pools must be in SECTIONS (CLI doctor)"
    );
    assert!(
        NO_NETWORK_SECTIONS.iter().any(|(k, _)| *k == "pools"),
        "pools must be in NO_NETWORK_SECTIONS (offline status doctor)"
    );

    let context = ctx(
        config_with_pool_and_pinned_refs(),
        Some(&current_version_stamp()),
        Vec::new(),
        Vec::new(),
    );
    let text = render_human(&build_report(&context)).join("\n");
    assert!(text.contains("[OAuth seat pools]"), "{text}");
}

/// End-to-end through the real gather: a stored seat with no matching
/// provider entry surfaces on the report, and the run leaves the credentials
/// file byte-identical.
#[test]
fn full_run_reports_an_orphan_seat_without_touching_the_store() {
    crate::test_child::in_child(
        module_path!(),
        "full_run_reports_an_orphan_seat_without_touching_the_store",
        &[],
        |home| {
            crate::test_child::current_thread(async {
                let cfg_dir = home.join("routectl");
                std::fs::create_dir_all(&cfg_dir).unwrap();
                let config_path = cfg_dir.join("config.toml");
                std::fs::write(
                    &config_path,
                    format!(
                        "version = {CURRENT_CONFIG_VERSION}\n[providers.anthropic]\n\
             format = \"anthropic-messages\"\nbase_url = \"https://api.anthropic.com\"\n\
             credential = \"oauth://anthropic#seat-b\"\nauth = \"bearer\"\n"
                    )
                    .as_bytes(),
                )
                .unwrap();

                // Two stored seats: the label-pinned one the config reaches, and the
                // default seat nothing references.
                let creds_path = cfg_dir.join("credentials.json");
                std::fs::write(
                    &creds_path,
                    br#"{"schema_version":1,"providers":{
            "anthropic":{"access_token":"at-orphan","refresh_token":"rt-orphan",
              "expires_at_unix":9999999999,"scopes":["user:inference"],"obtained_at_unix":0},
            "anthropic#seat-b":{"access_token":"at-used","refresh_token":"rt-used",
              "expires_at_unix":9999999999,"scopes":["user:inference"],"obtained_at_unix":0}
        }}"#,
                )
                .unwrap();
                set_mode(&creds_path, 0o600);

                let before = snapshot_dir(home);
                let context = gather_context_no_network(
                    &config_path,
                    GatherSources::Disk,
                    &[],
                    &crate::local_time::LocalZone::utc(),
                )
                .await;
                let report = build_report_no_network(&context);
                let after = snapshot_dir(home);

                assert_eq!(before, after, "the seat scan must not mutate any file");
                assert_eq!(
                    find(&report.findings, "seats", "anthropic").status,
                    Status::Warn
                );
                assert!(
                    !report
                        .findings
                        .iter()
                        .any(|f| f.section == "seats" && f.name == "anthropic#seat-b"),
                    "the referenced seat must not be reported as an orphan"
                );
                let human = render_human(&report).join("\n");
                assert!(!human.contains("at-orphan"), "token leaked: {human}");
                assert!(!human.contains("rt-orphan"), "token leaked: {human}");
            });
        },
    );
}

/// End-to-end: a doctor run over a config with an `oauth://` provider and
/// a populated managed secret directory leaves the config dir, the
/// credentials record, and the secret dir byte-identical -- the oauth
/// presence check uses `probe_local` (no refresh) and the orphan scan is
/// read-only.
#[test]
fn full_run_leaves_secret_dir_byte_identical() {
    crate::test_child::in_child(
        module_path!(),
        "full_run_leaves_secret_dir_byte_identical",
        &[],
        |home| {
            crate::test_child::current_thread(async {
                let cfg_dir = home.join("routectl");
                std::fs::create_dir_all(&cfg_dir).unwrap();
                let config_path = cfg_dir.join("config.toml");
                std::fs::write(
                    &config_path,
                    format!(
                        "version = {CURRENT_CONFIG_VERSION}\n[providers.anthropic]\n\
             format = \"anthropic-messages\"\nbase_url = \"https://api.anthropic.com\"\n\
             credential = \"oauth://anthropic\"\nauth = \"bearer\"\n"
                    )
                    .as_bytes(),
                )
                .unwrap();

                let creds_path = cfg_dir.join("credentials.json");
                std::fs::write(&creds_path, br#"{"schema_version":1,"providers":{}}"#).unwrap();
                set_mode(&creds_path, 0o600);

                let secret_dir = cfg_dir.join("secrets");
                std::fs::create_dir_all(&secret_dir).unwrap();
                set_mode(&secret_dir, 0o700);
                let orphan = secret_dir.join("stranded-key");
                std::fs::write(&orphan, b"secret-bytes").unwrap();
                set_mode(&orphan, 0o600);

                let before = snapshot_dir(home);
                let context =
                    gather_context(&config_path, &[], &crate::local_time::LocalZone::utc()).await;
                let report = build_report(&context);
                let after = snapshot_dir(home);

                assert_eq!(
                    before, after,
                    "a doctor run must not mutate, create, or delete any file"
                );
                let orphan_finding = find(&report.findings, "secrets", "stranded-key");
                assert_eq!(orphan_finding.status, Status::Warn);
                assert!(orphan.exists(), "the orphan secret must survive the run");
            });
        },
    );
}

#[test]
fn store_open_error_never_discloses_the_full_credentials_path() {
    // Every path-bearing variant embeds the FULL store path in its Display
    // (SchemaMismatch/CorruptedFile via `path`, Io via the interpolated
    // message); the sanitized message keeps only the failure class +
    // basename.
    let full = "/home/someone/.config/routectl/credentials.json";
    let schema = sanitize_store_open_error(&OAuthError::SchemaMismatch {
        found: 1,
        expected: 2,
        path: full.to_string(),
    });
    assert!(!schema.contains(full), "path leaked: {schema}");
    assert!(!schema.contains("/home/someone"), "dir leaked: {schema}");
    assert!(schema.contains("credentials.json"), "{schema}");

    let corrupt = sanitize_store_open_error(&OAuthError::CorruptedFile {
        path: full.to_string(),
        detail: "trailing comma at line 4".to_string(),
    });
    assert!(!corrupt.contains(full), "path leaked: {corrupt}");
    assert!(!corrupt.contains("/home/someone"), "dir leaked: {corrupt}");
    assert!(corrupt.contains("credentials.json"), "{corrupt}");

    // The Io variant interpolates the path mid-message, so it too must be
    // reduced to a class-only string.
    let io = sanitize_store_open_error(&OAuthError::Io(format!(
        "credentials file {full} has permissions 644; use chmod 600"
    )));
    assert!(!io.contains(full), "path leaked: {io}");
    assert!(!io.contains("/home/someone"), "dir leaked: {io}");
    assert!(io.contains("credentials.json"), "{io}");
}

#[test]
fn store_open_error_wildcard_is_a_path_free_class_message() {
    // A variant the sanitizer does not special-case must NOT forward its
    // raw Display (the enum is #[non_exhaustive] and a future variant could
    // embed a path); the fallback is a fixed class-only message.
    let msg = sanitize_store_open_error(&OAuthError::Internal(
        "/home/someone/.config/routectl/credentials.json is wedged".to_string(),
    ));
    assert!(!msg.contains("/home/someone"), "path leaked: {msg}");
    assert!(msg.contains("credentials.json"), "{msg}");
}

#[test]
fn config_load_error_redacts_a_secret_bearing_parse_error() {
    // The loader wraps the toml diagnostic as `config parse error in
    // <path>: TOML parse error ...`; a mistyped secret in the numeric
    // `port` field lands verbatim in the `invalid type:` clause.
    let raw = "config parse error in `/home/someone/.config/routectl/config.toml`: \
               TOML parse error at line 5, column 8\n  |\n5 | port = \"sk-live-LEAKED\"\n  \
               |        ^^^^^^^^^^^^^^^^\ninvalid type: string \"sk-live-LEAKED\", expected u16";
    let redacted = redact_config_load_error(raw);
    assert!(!redacted.contains("sk-live-LEAKED"), "{redacted}");
    // Dropping everything before the toml header also drops the wrapping
    // config path.
    assert!(!redacted.contains("/home/someone"), "{redacted}");
    assert!(redacted.contains("line 5, column 8"), "{redacted}");
    assert!(redacted.contains("port"), "{redacted}");
}

#[test]
fn config_load_error_sanitizes_path_bearing_non_parse_errors() {
    // The loader formats an unreadable config with the FULL filesystem path;
    // it must collapse to a path-free class message.
    let unreadable = "cannot read config `/home/someone/.config/routectl/config.toml`: \
                      Permission denied (os error 13)";
    let redacted = redact_config_load_error(unreadable);
    assert!(!redacted.contains("/home/someone"), "{redacted}");
    assert!(!redacted.contains("config.toml"), "{redacted}");
}

#[test]
fn config_load_error_keeps_a_path_free_error_verbatim() {
    // A version/legacy-key rejection carries no path or value, so it stays
    // actionable rather than being reduced to a class message.
    let raw = "config schema v9, this binary expects v3";
    assert_eq!(redact_config_load_error(raw), raw);
}

#[test]
fn rendered_report_leaks_neither_a_config_secret_nor_a_store_path() {
    // End-to-end through BOTH renderers: a version finding built from a
    // redacted parse error and an auth finding built from a sanitized
    // store-open error must not surface the secret or the full path in the
    // human render OR the JSON serialization.
    const SECRET: &str = "sk-live-REPORT-LEAK";
    const FULL_PATH: &str = "/home/someone/.config/routectl/credentials.json";

    let raw_load_error = format!(
        "config parse error in `/home/someone/.config/routectl/config.toml`: \
         TOML parse error at line 5, column 8\n  |\n5 | port = \"{SECRET}\"\n  \
         |        ^^^^^^\ninvalid type: string \"{SECRET}\", expected u16"
    );
    let raw_store_error =
        OAuthError::Io(format!("open {FULL_PATH}: Permission denied (os error 13)"));

    let context = DoctorContext {
        config: Config::default(),
        raw_config: Some("version = 3\n".to_string()),
        config_load_error: Some(redact_config_load_error(&raw_load_error)),
        accepted_config_version: None,
        probes: Vec::new(),
        seats: Vec::new(),
        auth_store_error: Some(sanitize_store_open_error(&raw_store_error)),
        secret_checks: Vec::new(),
        orphan_secrets: Vec::new(),
        orphan_seats: Vec::new(),
        probe_results: Vec::new(),
        would_trim: None,
        cache_ignore: empty_cache_report(),
        now_unix: 1_000,
        binary_version: "test",
        capability: CapabilityInputs {
            panel_unavailable: Some(redact_config_load_error(&raw_load_error)),
        },
        capability_matrix: CapabilityMatrixSource::Unavailable("config_unavailable"),
        matrix_origin: MatrixOrigin::LedgerReplay,
        beta_seed: routectl_router::BetaSeedScope::EMPTY,
        pricing: Vec::new(),
        knobs: Vec::new(),
        tuning: Vec::new(),
        reload_failure: None,
        parked_seats: Vec::new(),
        unusable_seats: Vec::new(),
        leftover_catalog_files: Vec::new(),
        login_config: None,
        legacy_folders: Vec::new(),
    };
    let report = build_report(&context);

    // Both the version and auth findings must be present and failing.
    assert_eq!(
        find(&report.findings, "version", "config schema").status,
        Status::Fail
    );
    assert_eq!(
        find(&report.findings, "auth", "oauth credentials").status,
        Status::Fail
    );

    let human = render_human(&report).join("\n");
    let json = serde_json::to_string(&report).expect("report serializes");
    for surface in [&human, &json] {
        assert!(!surface.contains(SECRET), "config secret leaked: {surface}");
        assert!(!surface.contains(FULL_PATH), "store path leaked: {surface}");
        assert!(
            !surface.contains("/home/someone"),
            "a directory leaked: {surface}"
        );
    }
}

/// The no-network section list is exactly [`SECTIONS`] minus the `probe`
/// entry, order preserved: `probe` is present in the full list and absent
/// from the no-network one.
#[test]
fn no_network_sections_are_sections_minus_probe() {
    let full: Vec<&str> = SECTIONS.iter().map(|(k, _)| *k).collect();
    let no_net: Vec<&str> = NO_NETWORK_SECTIONS.iter().map(|(k, _)| *k).collect();
    assert!(full.contains(&"probe"), "SECTIONS must contain probe");
    assert!(
        !no_net.contains(&"probe"),
        "no-network sections must omit probe"
    );
    let expected: Vec<&str> = full.iter().copied().filter(|k| *k != "probe").collect();
    assert_eq!(
        no_net, expected,
        "no-network sections must equal SECTIONS minus probe, order preserved"
    );
}

/// The operator-facing battery table in `docs/CONFIGURATION.md`, as the
/// section key of each row in document order.
///
/// The table went stale twice by omission (a new section landed with no row),
/// which no gate caught: the table is prose, and the section list it documents
/// lives in another crate directory. `include_str!` also makes a moved or
/// renamed docs file a compile error rather than a silently skipped check.
fn documented_battery_sections() -> Vec<String> {
    const CONFIGURATION_MD: &str = include_str!("../../../../../docs/CONFIGURATION.md");
    const TABLE_INTRO: &str = "The battery sections, in render order:";

    let mut lines = CONFIGURATION_MD.lines();
    lines
        .by_ref()
        .find(|line| line.trim() == TABLE_INTRO)
        .expect("battery table intro line present in docs/CONFIGURATION.md");

    lines
        .skip_while(|line| !line.starts_with("| Section "))
        .skip(2)
        .take_while(|line| line.starts_with('|'))
        .map(|row| {
            let first_cell = row
                .trim_start_matches('|')
                .split('|')
                .next()
                .expect("a table row has a first cell");
            let key = first_cell
                .split('`')
                .nth(1)
                .expect("each battery row names its section key in backticks");
            key.to_string()
        })
        .collect()
}

/// Every [`SECTIONS`] key is documented in the battery table, in render
/// order, and the table names no section the battery does not run.
#[test]
fn battery_table_documents_every_section_in_render_order() {
    // Arrange: the section keys the command runs, in render order.
    let rendered: Vec<String> = SECTIONS.iter().map(|(key, _)| (*key).to_string()).collect();

    // Act: the section keys the operator docs publish, in document order.
    let documented = documented_battery_sections();

    // Assert: same keys, same order -- an added section with no row, a
    // removed section with a surviving row, and a reordered battery all fail.
    assert_eq!(
        documented, rendered,
        "docs/CONFIGURATION.md's battery table must list every SECTIONS key in render order"
    );
}

/// The no-network gather leaves `probe_results` empty (no
/// `gather_probe_results` -> no `CompositeStore`/`probe_all` dial), and a
/// report built from it carries no `probe` section rows.
#[tokio::test]
#[serial_test::serial]
async fn gather_context_no_network_yields_no_probe_results() {
    let tmp = tempfile::tempdir().unwrap();
    let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", tmp.path());
    let cfg_dir = tmp.path().join("routectl");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    let config_path = cfg_dir.join("config.toml");
    std::fs::write(
        &config_path,
        format!(
            "version = {CURRENT_CONFIG_VERSION}\n[providers.anthropic]\n\
             format = \"anthropic-messages\"\nbase_url = \"https://api.anthropic.com\"\n\
             credential = \"oauth://anthropic\"\nauth = \"bearer\"\n"
        )
        .as_bytes(),
    )
    .unwrap();
    let creds_path = cfg_dir.join("credentials.json");
    std::fs::write(&creds_path, br#"{"schema_version":1,"providers":{}}"#).unwrap();
    set_mode(&creds_path, 0o600);

    let context = gather_context_no_network(
        &config_path,
        GatherSources::Disk,
        &[],
        &crate::local_time::LocalZone::utc(),
    )
    .await;
    assert!(
        context.probe_results.is_empty(),
        "the no-network gather must not populate probe results"
    );
    // The gather populates the capability matrix source. Under the hermetic
    // XDG this run has no usage ledger, so the source is unavailable (cold)
    // rather than a silent empty.
    assert!(
        matches!(
            context.capability_matrix,
            CapabilityMatrixSource::Unavailable(_)
        ),
        "a run with no ledger reports the matrix unavailable, never empty"
    );

    let report = build_report_no_network(&context);
    assert!(
        report.findings.iter().all(|f| f.section != "probe"),
        "a no-network report must carry no probe findings"
    );
}

/// `build_report_no_network` keeps the schema version, emits no `probe`
/// rows, and its findings are exactly the network report's non-probe
/// findings for the same context.
#[test]
fn build_report_no_network_matches_network_minus_probe() {
    let mut context = ctx(
        config_referencing_anthropic(),
        Some(&current_version_stamp()),
        vec![("anthropic", LocalProbe::Present)],
        Vec::new(),
    );
    context.probe_results = vec![("anthropic".to_string(), ProbeOutcome::Reachable)];

    let network = build_report(&context);
    let no_net = build_report_no_network(&context);

    assert_eq!(no_net.schema_version, 32);
    assert!(
        no_net.findings.iter().all(|f| f.section != "probe"),
        "no-network report must have no probe rows"
    );
    assert!(
        network.findings.iter().any(|f| f.section == "probe"),
        "the network report must have probe rows for the same context"
    );

    let network_non_probe: Vec<&Finding> = network
        .findings
        .iter()
        .filter(|f| f.section != "probe")
        .collect();
    let no_net_all: Vec<&Finding> = no_net.findings.iter().collect();
    assert_eq!(
        no_net_all, network_non_probe,
        "non-probe sections must be byte-identical across the two builders"
    );
}

/// The shared gather body cannot drift: the network and no-network entry
/// points, run against the same fixture, produce identical non-probe
/// findings. A field added in one path but not the other would break this.
#[tokio::test]
#[serial_test::serial]
async fn network_and_no_network_gather_agree_outside_probe() {
    let tmp = tempfile::tempdir().unwrap();
    let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", tmp.path());
    let cfg_dir = tmp.path().join("routectl");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    let config_path = cfg_dir.join("config.toml");
    std::fs::write(&config_path, current_version_stamp().as_bytes()).unwrap();
    let creds_path = cfg_dir.join("credentials.json");
    std::fs::write(&creds_path, br#"{"schema_version":1,"providers":{}}"#).unwrap();
    set_mode(&creds_path, 0o600);

    let network = gather_context(&config_path, &[], &crate::local_time::LocalZone::utc()).await;
    let no_network = gather_context_no_network(
        &config_path,
        GatherSources::Disk,
        &[],
        &crate::local_time::LocalZone::utc(),
    )
    .await;

    // Both contexts fed through the no-network builder must agree: the
    // shared gather body produced the same non-probe inputs on both paths.
    let from_network = build_report_no_network(&network);
    let from_no_network = build_report_no_network(&no_network);
    assert_eq!(
        from_network.findings, from_no_network.findings,
        "the shared gather body must yield identical non-probe findings on both entry points"
    );
}

/// The capability-matrix data path: availability as a first-class tri-state.
/// Honest-`Empty` is reserved for a readable, revision-matched ledger with
/// zero post-boundary rows; every unreadable / cold / foreign-boundary /
/// unparseable-config case is `Unavailable` with a path-free class token.
mod capability_matrix {
    use super::*;
    use routectl_router::FROZEN_CATALOG_VERSION;
    use routectl_usage::open;
    use rusqlite::params;
    use tempfile::TempDir;

    fn config_at(db_path: &std::path::Path) -> Config {
        let mut config = Config::default();
        config.usage.db_path = db_path.to_path_buf();
        // Owns the fixture lane under the kind `seed_broken` records.
        config.providers.insert(
            "gpt-nick".to_string(),
            routectl_router::ProviderEntry::openai_compat(
                "https://gpt.example.test/v1",
                "literal:k",
            ),
        );
        config
    }

    fn seed_tombstone(conn: &rusqlite::Connection, ts: i64, cat: i64, ov: i64) {
        conn.execute(
            "INSERT INTO capability_events (ts, lane_key, capability, verdict, phase, source, \
             tier, evidence_class, upstream_token, catalog_version, overlay_revision) \
             VALUES (?1, '', '', 'tombstone', '', '', '', NULL, NULL, ?2, ?3)",
            params![ts, cat, ov],
        )
        .expect("seed tombstone");
    }

    fn seed_broken(conn: &rusqlite::Connection, ts: i64, lane: &str, cap: &str, cat: i64, ov: i64) {
        conn.execute(
            "INSERT INTO capability_events (ts, lane_key, capability, verdict, phase, source, \
             tier, evidence_class, upstream_token, catalog_version, overlay_revision, \
             provider_kind, vocab_version) \
             VALUES (?1, ?2, ?3, 'broken', 'f1', 'live', 'self-identifying', NULL, NULL, ?4, ?5, \
             'openai-compat', ?6)",
            params![
                ts,
                lane,
                cap,
                cat,
                ov,
                routectl_router::CURRENT_VOCAB_VERSION
            ],
        )
        .expect("seed broken negative");
    }

    #[test]
    fn config_parse_failure_is_unavailable_never_empty() {
        // A config that would not parse: the db path and revision knobs are
        // untrusted, so the matrix reports unavailable rather than an
        // empty-from-default read.
        let tmp = TempDir::new().expect("tempdir");
        let config = config_at(&tmp.path().join("usage.db"));

        let source = gather_capability_matrix(&config, true, routectl_router::BetaSeedScope::EMPTY);
        assert!(
            matches!(
                source,
                CapabilityMatrixSource::Unavailable("config_unavailable")
            ),
            "a config parse failure is unavailable, not empty"
        );
    }

    #[test]
    fn absent_ledger_is_unavailable_not_empty() {
        // No ledger yet: there is no readable, matched source, so this is
        // unavailable (a distinct signal from an honest zero-row empty).
        let tmp = TempDir::new().expect("tempdir");
        let config = config_at(&tmp.path().join("absent.db"));

        let source =
            gather_capability_matrix(&config, false, routectl_router::BetaSeedScope::EMPTY);
        assert!(
            matches!(source, CapabilityMatrixSource::Unavailable("no_data")),
            "an absent ledger is unavailable, never a silent empty"
        );
    }

    #[test]
    fn unreadable_ledger_is_unavailable_with_path_free_token() {
        let tmp = TempDir::new().expect("tempdir");
        let ledger = tmp.path().join("usage.db");
        std::fs::write(&ledger, b"this is not a sqlite database").expect("write junk");
        let config = config_at(&ledger);

        let CapabilityMatrixSource::Unavailable(code) =
            gather_capability_matrix(&config, false, routectl_router::BetaSeedScope::EMPTY)
        else {
            panic!("an unreadable ledger must be unavailable");
        };
        assert!(
            !code.contains('/') && !code.contains("usage.db"),
            "the class token must be path-free: {code}"
        );
    }

    #[test]
    fn a_too_old_schema_is_distinguishable_from_a_cold_ledger() {
        // Doctor never migrates the ledger (it may be a live daemon's file),
        // so a never-migrated file reaches this gather path exactly as a
        // too-old-schema ledger would in the field.
        let tmp = TempDir::new().expect("tempdir");
        let ledger = tmp.path().join("usage.db");
        rusqlite::Connection::open(&ledger).expect("create never-migrated sqlite file");
        let config = config_at(&ledger);

        let source =
            gather_capability_matrix(&config, false, routectl_router::BetaSeedScope::EMPTY);
        assert!(
            matches!(
                source,
                CapabilityMatrixSource::Unavailable("version_too_old")
            ),
            "a too-old schema must render its own code, not the cold-ledger one"
        );

        // Positive control: the absent-ledger sibling case renders a
        // DIFFERENT code from the same function -- proving the two states
        // were, and without the split would remain, distinguishable only by
        // accident rather than by design.
        let cold = gather_capability_matrix(
            &config_at(&tmp.path().join("absent.db")),
            false,
            routectl_router::BetaSeedScope::EMPTY,
        );
        assert!(
            matches!(cold, CapabilityMatrixSource::Unavailable("no_data")),
            "the cold-ledger sibling case renders its own distinct code"
        );
    }

    #[test]
    fn matched_zero_row_ledger_is_honest_empty() {
        // Readable ledger, tombstone matching this run's revision, no
        // post-boundary rows: the one case that is honestly empty.
        let tmp = TempDir::new().expect("tempdir");
        let ledger = tmp.path().join("usage.db");
        let db = open(&ledger).expect("open ledger");
        seed_tombstone(db.conn(), 100, i64::from(FROZEN_CATALOG_VERSION), 0);
        drop(db);
        let config = config_at(&ledger);

        assert!(
            matches!(
                gather_capability_matrix(&config, false, routectl_router::BetaSeedScope::EMPTY),
                CapabilityMatrixSource::Empty { .. }
            ),
            "a readable, matched, zero-row ledger is honest-empty"
        );
    }

    #[test]
    fn foreign_revision_tombstone_is_unavailable() {
        let tmp = TempDir::new().expect("tempdir");
        let ledger = tmp.path().join("usage.db");
        let db = open(&ledger).expect("open ledger");
        // Tombstone stamped an overlay revision other than the frozen one, as a
        // ledger written by an earlier build can be until the daemon's next
        // boot restates past it.
        seed_tombstone(db.conn(), 100, i64::from(FROZEN_CATALOG_VERSION), 7);
        drop(db);
        let config = config_at(&ledger);

        assert!(
            matches!(
                gather_capability_matrix(&config, false, routectl_router::BetaSeedScope::EMPTY),
                CapabilityMatrixSource::Unavailable("revision_mismatch")
            ),
            "a foreign-revision tombstone is unavailable, not empty"
        );
    }

    #[test]
    fn matching_slice_replays_and_pins_one_age_anchor() {
        // A matching tombstone plus a post-boundary negative stamped in the
        // FUTURE: the entry replays, and the future-dated row clamps to the
        // reader's single pinned `now` (age zero, never negative).
        let tmp = TempDir::new().expect("tempdir");
        let ledger = tmp.path().join("usage.db");
        let db = open(&ledger).expect("open ledger");
        let far_future = i64::MAX / 2;
        seed_tombstone(db.conn(), 100, i64::from(FROZEN_CATALOG_VERSION), 0);
        seed_broken(
            db.conn(),
            far_future,
            "gpt-nick#upstream",
            "web_search",
            i64::from(FROZEN_CATALOG_VERSION),
            0,
        );
        drop(db);
        let config = config_at(&ledger);

        let CapabilityMatrixSource::Available {
            entries,
            now,
            now_ms,
            ..
        } = gather_capability_matrix(&config, false, routectl_router::BetaSeedScope::EMPTY)
        else {
            panic!("a matching tombstone with a post-boundary row must be Available");
        };
        assert!(
            now_ms > 0,
            "the pinned epoch-ms anchor is a real wall-clock reading"
        );
        let entry = entries
            .iter()
            .find(|e| e.state_key == "gpt-nick#upstream" && e.feature_key == "web_search")
            .expect("the replayed negative is resident");
        assert!(
            entry.last_seen <= now,
            "a future-dated row clamps to the pinned now (age never negative)"
        );
        assert_eq!(
            now.duration_since(entry.last_seen),
            std::time::Duration::ZERO,
            "the age anchor is pinned once; a future-dated row maps to age zero"
        );
    }

    #[test]
    fn gather_leaves_db_byte_identical() {
        let tmp = TempDir::new().expect("tempdir");
        let ledger = tmp.path().join("usage.db");
        let db = open(&ledger).expect("open ledger");
        seed_tombstone(db.conn(), 100, i64::from(FROZEN_CATALOG_VERSION), 0);
        seed_broken(
            db.conn(),
            200,
            "gpt-nick#upstream",
            "web_search",
            i64::from(FROZEN_CATALOG_VERSION),
            0,
        );
        drop(db);
        let before = std::fs::read(&ledger).expect("read ledger before");

        let _ = gather_capability_matrix(
            &config_at(&ledger),
            false,
            routectl_router::BetaSeedScope::EMPTY,
        );

        let after = std::fs::read(&ledger).expect("read ledger after");
        assert_eq!(
            before, after,
            "the read-only matrix gather must not mutate the usage db"
        );
    }
}

/// The capability matrix panel: lane-by-capability grid assembled from the
/// three signal layers through the shared display resolver.
mod matrix_panel {
    use super::*;

    use std::time::{Duration, Instant};

    use routectl_core::capability::{
        EvidenceSource, FailurePhase, SignalTier, Verdict, WELL_KNOWN_CAPABILITY_KEYS,
    };
    use routectl_router::{
        CapabilityMatrixPanel, LearnedRegistryEntry, MatrixAvailability, MatrixCell,
    };

    /// The learned lanes `matrix_config`'s two models dispatch to.
    const LANE_A: &str = "p#m-a";
    const LANE_B: &str = "p#m-b";

    /// A config with one provider `p` and two routed model lanes.
    fn matrix_config() -> Config {
        toml::from_str(
            "version = 3\n\
             [providers.p]\n\
             format = \"openai-chat\"\n\
             base_url = \"https://x\"\n\
             credential = \"literal:k\"\n\
             auth = \"bearer\"\n\
             [models.laneA]\n\
             provider = \"p\"\n\
             upstream = \"m-a\"\n\
             [models.laneB]\n\
             provider = \"p\"\n\
             upstream = \"m-b\"\n",
        )
        .expect("matrix config parses")
    }

    fn entry(
        state_key: &str,
        feature: &str,
        verdict: Verdict,
        source: EvidenceSource,
        last_seen: Instant,
    ) -> LearnedRegistryEntry {
        LearnedRegistryEntry {
            state_key: state_key.to_string(),
            feature_key: feature.to_string(),
            verdict,
            signal_tier: SignalTier::SelfIdentifying,
            observations: 1,
            first_seen: last_seen,
            last_seen,
            expires_at: last_seen,
            evidence_class: None,
            phase: FailurePhase::F1,
            source,
            recheck_owned: false,
            value: None,
        }
    }

    fn matrix_ctx(source: CapabilityMatrixSource) -> DoctorContext {
        let base = ctx(
            matrix_config(),
            Some(&current_version_stamp()),
            Vec::new(),
            Vec::new(),
        );
        DoctorContext {
            capability_matrix: source,
            ..base
        }
    }

    fn find_cell<'a>(panel: &'a CapabilityMatrixPanel, lane: &str, cap: &str) -> &'a MatrixCell {
        let li = panel
            .lanes
            .iter()
            .position(|l| l.lane == lane)
            .unwrap_or_else(|| panic!("lane {lane} missing"));
        let ci = panel
            .columns
            .iter()
            .position(|c| c == cap)
            .unwrap_or_else(|| panic!("column {cap} missing"));
        &panel.lanes[li].cells[ci]
    }

    #[test]
    fn seeded_registry_renders_mixed_cells_across_lanes_and_columns() {
        let now = Instant::now();
        let entries = vec![
            entry(
                LANE_A,
                "web_search",
                Verdict::VerifiedWorking,
                EvidenceSource::Live,
                now,
            ),
            entry(
                LANE_A,
                "thinking",
                Verdict::LearnedBroken(FailurePhase::F1),
                EvidenceSource::Probe,
                now,
            ),
            entry(
                LANE_B,
                "custom_tool",
                Verdict::VerifiedWorking,
                EvidenceSource::Live,
                now,
            ),
        ];
        let ctx = matrix_ctx(CapabilityMatrixSource::Available {
            entries,
            now,
            now_ms: 0,
            replay: Some(MatrixReplaySummary::default()),
            seed_clears: Vec::new(),
        });

        let panel = build_capability_matrix_panel(&ctx);
        assert_eq!(panel.availability, MatrixAvailability::Available);
        // The well-known columns lead; the observed non-well-known key
        // becomes an other column.
        let leading: Vec<&str> = panel.columns[..WELL_KNOWN_CAPABILITY_KEYS.len()]
            .iter()
            .map(String::as_str)
            .collect();
        assert_eq!(leading, WELL_KNOWN_CAPABILITY_KEYS);
        assert!(leading.contains(&"forced_tool_choice"));
        assert!(panel.columns.iter().any(|c| c == "custom_tool"));

        // Verified live cell.
        let verified = find_cell(&panel, LANE_A, "web_search");
        assert_eq!(verified.verdict, "verified");
        assert_eq!(verified.source, Some("live"));
        assert_eq!(verified.supported, Some(true));
        assert!(verified.age_ms.is_some());

        // Learned-broken probe cell.
        let broken = find_cell(&panel, LANE_A, "thinking");
        assert_eq!(broken.verdict, "broken");
        assert_eq!(broken.source, Some("probe"));
        assert_eq!(broken.supported, Some(false));

        // Other-column cell on laneB.
        let other = find_cell(&panel, LANE_B, "custom_tool");
        assert_eq!(other.verdict, "verified");
        assert_eq!(other.source, Some("live"));

        // A column with no signal for a lane resolves unknown.
        let unknown = find_cell(&panel, LANE_B, "web_search");
        assert_eq!(unknown.verdict, "unknown");
        assert_eq!(unknown.source, None);
    }

    #[test]
    fn every_observed_other_key_renders_as_a_column() {
        let now = Instant::now();
        let now_ms = 1_800_000_000_000;
        let keys: Vec<String> = (0..12).map(|i| format!("other_{i:02}")).collect();
        let entries: Vec<LearnedRegistryEntry> = keys
            .iter()
            .map(|key| LearnedRegistryEntry {
                verdict: Verdict::LearnedBroken(FailurePhase::F1),
                expires_at: now + Duration::from_secs(100),
                ..entry(
                    LANE_A,
                    key,
                    Verdict::VerifiedWorking,
                    EvidenceSource::Live,
                    now,
                )
            })
            .collect();
        let ctx = matrix_ctx(CapabilityMatrixSource::Available {
            entries,
            now,
            now_ms,
            replay: Some(MatrixReplaySummary::default()),
            seed_clears: Vec::new(),
        });

        let panel = build_capability_matrix_panel(&ctx);
        let json = serde_json::to_value(&panel).expect("panel serializes");
        let human = crate::commands::doctor_panels::render_capability_matrix_panel(&panel);

        assert_eq!(
            panel.columns.len(),
            WELL_KNOWN_CAPABILITY_KEYS.len() + keys.len()
        );
        let fields: Vec<&str> = json
            .as_object()
            .expect("panel is an object")
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            fields,
            [
                "availability",
                "columns",
                "lanes",
                "replay",
                "source",
                "warm"
            ]
        );
        assert!(
            !human
                .lines()
                .any(|line| line.trim_start().starts_with("(+")),
            "{human}"
        );
        let lane_index = panel
            .lanes
            .iter()
            .position(|l| l.lane == LANE_A)
            .expect("lane A present");
        for key in &keys {
            let column = panel
                .columns
                .iter()
                .position(|c| c == key)
                .unwrap_or_else(|| panic!("column {key} missing"));
            let cell = find_cell(&panel, LANE_A, key);
            assert_eq!(cell.source, Some("live"), "{key}");
            assert_eq!(cell.action, "route_away", "{key}");
            assert_eq!(cell.expires_at_ms, Some(now_ms + 100_000), "{key}");
            let wire = &json["lanes"][lane_index]["cells"][column];
            assert_eq!(json["columns"][column], key.as_str());
            assert_eq!(wire["source"], "live", "{key}");
            assert_eq!(wire["action"], "route_away", "{key}");
            assert_eq!(wire["expires_at_ms"], now_ms + 100_000, "{key}");
            assert!(human.contains(key.as_str()), "{key} missing from {human}");
        }
    }

    #[test]
    fn availability_empty_and_unavailable_render_distinctly() {
        let empty = build_capability_matrix_panel(&matrix_ctx(CapabilityMatrixSource::Empty {
            replay: Some(MatrixReplaySummary::default()),
            seed_clears: Vec::new(),
        }));
        assert_eq!(empty.availability, MatrixAvailability::Empty);

        let unavailable = build_capability_matrix_panel(&matrix_ctx(
            CapabilityMatrixSource::Unavailable("revision_mismatch"),
        ));
        assert_eq!(
            unavailable.availability,
            MatrixAvailability::Unavailable {
                code: "revision_mismatch"
            }
        );
        // Config lanes still render even when the learned source is absent.
        assert!(!unavailable.lanes.is_empty());
    }

    #[test]
    // `Duration::from_days` is unstable in this crate, so the day span is
    // built from seconds; the suboptimal-units lint's suggestion does not
    // compile here.
    #[allow(clippy::duration_suboptimal_units)]
    fn stale_flags_fire_for_verified_cells() {
        // now is 30 days past the seeded cell's last_seen; the hint is 14
        // days, so the verified cell is stale.
        let base = Instant::now();
        let now = base + Duration::from_secs(30 * 86_400);
        let entries = vec![entry(
            LANE_A,
            "web_search",
            Verdict::VerifiedWorking,
            EvidenceSource::Live,
            base,
        )];
        let ctx = matrix_ctx(CapabilityMatrixSource::Available {
            entries,
            now,
            now_ms: 0,
            replay: Some(MatrixReplaySummary::default()),
            seed_clears: Vec::new(),
        });

        let panel = build_capability_matrix_panel(&ctx);
        assert!(
            find_cell(&panel, LANE_A, "web_search").stale,
            "a verified cell older than the hint is stale"
        );
        assert!(
            !find_cell(&panel, LANE_A, "structured_output").stale,
            "a cell with no learned entry is never stale"
        );
    }

    /// The stale flag of a verified cell last seen `age_days` whole days ago.
    #[allow(clippy::duration_suboptimal_units)]
    fn verified_cell_is_stale_at(age_days: u64) -> bool {
        let base = Instant::now();
        let now = base + Duration::from_secs(age_days * 86_400 + 60);
        let entries = vec![entry(
            LANE_A,
            "web_search",
            Verdict::VerifiedWorking,
            EvidenceSource::Live,
            base,
        )];
        let ctx = matrix_ctx(CapabilityMatrixSource::Available {
            entries,
            now,
            now_ms: 0,
            replay: Some(MatrixReplaySummary::default()),
            seed_clears: Vec::new(),
        });
        find_cell(&build_capability_matrix_panel(&ctx), LANE_A, "web_search").stale
    }

    #[test]
    fn stale_threshold_is_fourteen_whole_days() {
        assert!(
            !verified_cell_is_stale_at(14),
            "a verified cell 14 days old is not yet stale"
        );
        assert!(
            verified_cell_is_stale_at(15),
            "a verified cell 15 days old is stale"
        );
    }

    #[test]
    fn learned_lane_without_config_entry_renders_unrouted() {
        let now = Instant::now();
        let entries = vec![entry(
            "ghost",
            "web_search",
            Verdict::VerifiedWorking,
            EvidenceSource::Live,
            now,
        )];
        let ctx = matrix_ctx(CapabilityMatrixSource::Available {
            entries,
            now,
            now_ms: 0,
            replay: Some(MatrixReplaySummary::default()),
            seed_clears: Vec::new(),
        });

        let panel = build_capability_matrix_panel(&ctx);
        let ghost = panel
            .lanes
            .iter()
            .find(|l| l.lane == "ghost")
            .expect("orphan ledger lane rendered");
        assert!(!ghost.routed, "a lane with no config entry is unrouted");
    }
}

/// Cross-surface: a real seeded usage ledger, gathered through the read-only
/// matrix path, resolves against the parsed config's overrides and
/// renders coherently on BOTH the human battery and the `--json` panel. Where
/// the sibling `matrix_panel` mod injects a synthetic source and asserts
/// struct fields, this pins the whole seam -- seed -> gather -> build ->
/// render -- across both output surfaces at once.
mod seeded_matrix_surfaces {
    use super::*;

    use std::time::{SystemTime, UNIX_EPOCH};

    use routectl_router::FROZEN_CATALOG_VERSION;
    use routectl_usage::{CapabilityEvent, insert_capability_event, open};
    use serde_json::Value;
    use tempfile::TempDir;

    /// The learned lanes `config_at`'s two models dispatch to.
    const LANE_A: &str = "p#m-a";
    const LANE_B: &str = "p#m-b";

    /// Current epoch milliseconds, so seeded rows sit just behind the reader's
    /// pinned `now` and their ages stay small (never stale-flagged).
    fn now_ms() -> i64 {
        i64::try_from(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("clock after epoch")
                .as_millis(),
        )
        .expect("epoch ms fits i64")
    }

    /// A config with one openai-compat provider, two routed lanes, and a
    /// provider-scoped override, its usage DB pointed at `db`. `literal:` is
    /// accepted by the parser (rejected only at resolve time, which this
    /// read-only path never reaches).
    fn config_at(db: &Path) -> Config {
        let mut config: Config = toml::from_str(
            "version = 3\n\
             [providers.p]\n\
             format = \"openai-chat\"\n\
             base_url = \"https://x\"\n\
             credential = \"literal:k\"\n\
             auth = \"bearer\"\n\
             [models.laneA]\n\
             provider = \"p\"\n\
             upstream = \"m-a\"\n\
             [models.laneB]\n\
             provider = \"p\"\n\
             upstream = \"m-b\"\n\
             [capability.overrides.p]\n\
             force_supported = [\"prompt_caching\"]\n",
        )
        .expect("seeded matrix config parses");
        config.usage.db_path = db.to_path_buf();
        config
    }

    #[allow(clippy::too_many_arguments)]
    fn event(
        ts: i64,
        lane: &str,
        cap: &str,
        verdict: &str,
        phase: &str,
        source: &str,
        tier: &str,
        evidence: Option<&str>,
    ) -> CapabilityEvent {
        CapabilityEvent {
            ts,
            lane_key: lane.to_string(),
            capability: cap.to_string(),
            verdict: verdict.to_string(),
            phase: phase.to_string(),
            source: source.to_string(),
            tier: tier.to_string(),
            evidence_class: evidence.map(str::to_string),
            upstream_token: None,
            catalog_version: i64::from(FROZEN_CATALOG_VERSION),
            overlay_revision: 0,
            provider_kind: Some("openai-compat".to_string()),
            vocab_version: Some(routectl_router::CURRENT_VOCAB_VERSION),
        }
    }

    /// The `[lane][cap]` cell of the serialized matrix panel, resolved through
    /// the panel's own `columns` ordering.
    fn json_cell<'a>(panel: &'a Value, lane: &str, cap: &str) -> &'a Value {
        let columns = panel["columns"].as_array().expect("columns array");
        let ci = columns
            .iter()
            .position(|c| c == cap)
            .unwrap_or_else(|| panic!("column {cap} missing"));
        let lanes = panel["lanes"].as_array().expect("lanes array");
        let lane_obj = lanes
            .iter()
            .find(|l| l["lane"] == lane)
            .unwrap_or_else(|| panic!("lane {lane} missing"));
        &lane_obj["cells"][ci]
    }

    #[test]
    fn seeded_ledger_matrix_renders_mixed_verdicts_in_human_and_json() {
        // Arrange: a matched tombstone plus three post-boundary events at a
        // recent instant -- a verified live positive, a probe negative, and a
        // live negative on `prompt_caching` that the override will overrule.
        let tmp = TempDir::new().expect("tempdir");
        let ledger = tmp.path().join("usage.db");
        let db = open(&ledger).expect("open ledger");
        let ts = now_ms();
        let cat = i64::from(FROZEN_CATALOG_VERSION);
        let insert = |e: &CapabilityEvent| {
            insert_capability_event(db.conn(), e).expect("insert capability event");
        };
        insert(&CapabilityEvent::tombstone(ts, cat, 0));
        insert(&event(
            ts,
            LANE_A,
            "web_search",
            "verified",
            "f3",
            "live",
            "self-identifying",
            Some("schema_parse"),
        ));
        insert(&event(
            ts,
            LANE_A,
            "computer_use",
            "broken",
            "f1",
            "probe",
            "self-identifying",
            None,
        ));
        insert(&event(
            ts,
            LANE_A,
            "prompt_caching",
            "broken",
            "f1",
            "live",
            "self-identifying",
            None,
        ));
        drop(db);

        let config = config_at(&ledger);

        // Act 1: the real read-only gather replays the seeded ledger.
        let source =
            gather_capability_matrix(&config, false, routectl_router::BetaSeedScope::EMPTY);
        assert!(
            matches!(source, CapabilityMatrixSource::Available { .. }),
            "a matched tombstone with post-boundary rows must be Available"
        );

        let context = DoctorContext {
            capability_matrix: source,
            ..ctx(
                config,
                Some(&current_version_stamp()),
                Vec::new(),
                Vec::new(),
            )
        };

        // Act 2: build the report and both render surfaces.
        let report = build_report(&context);
        let human = render_human(&report).join("\n");
        let json = serde_json::to_value(&report).expect("report serializes");

        // Assert (human): the replayed state line plus the compact
        // `verdict[source]` tokens for every learned / override cell.
        assert!(
            human.contains("capability matrix:") && human.contains("learned registry replayed"),
            "human render must carry the replayed matrix state line: {human}"
        );
        for token in [
            "verified[live]->allow",
            "refused[probe]->route_away",
            "forced_supported[override]->allow",
        ] {
            assert!(
                human.contains(token),
                "human matrix must render the {token} cell: {human}"
            );
        }

        // Assert (json): the panel is Available and every cell carries its
        // verdict, source, polarity, and age -- an override cell wins over the
        // seeded negative, and a no-signal cell resolves to a sourceless
        // unknown.
        let panel = &json["panels"]["capability_matrix"];
        assert_eq!(panel["availability"]["state"], Value::from("available"));

        let verified = json_cell(panel, LANE_A, "web_search");
        assert_eq!(verified["verdict"], Value::from("verified"));
        assert_eq!(verified["source"], Value::from("live"));
        assert_eq!(verified["supported"], Value::from(true));
        assert!(
            verified["age_ms"].is_i64(),
            "a live cell carries a concrete age: {verified}"
        );
        assert_eq!(verified["stale"], Value::from(false));

        let broken = json_cell(panel, LANE_A, "computer_use");
        assert_eq!(broken["verdict"], Value::from("broken"));
        assert_eq!(broken["source"], Value::from("probe"));
        assert_eq!(broken["supported"], Value::from(false));
        assert_eq!(broken["evidence"], Value::from("authoritative"));
        assert_eq!(verified["evidence"], Value::from("verified"));

        // Override-won: the operator override overrules the seeded live
        // negative for the same cell.
        let overridden = json_cell(panel, LANE_A, "prompt_caching");
        assert_eq!(overridden["verdict"], Value::from("forced_supported"));
        assert_eq!(overridden["source"], Value::from("override"));
        for key in ["evidence", "ceiling", "ceiling_usable"] {
            let field = overridden
                .get(key)
                .unwrap_or_else(|| panic!("`{key}` is missing from {overridden}"));
            assert!(field.is_null(), "{key}: {overridden}");
        }
        assert!(
            overridden["age_ms"].is_null(),
            "an override cell carries no learned age: {overridden}"
        );

        let unknown = json_cell(panel, LANE_B, "web_search");
        assert_eq!(unknown["verdict"], Value::from("unknown"));
        assert!(
            unknown["source"].is_null() && unknown["supported"].is_null(),
            "a no-signal cell is a sourceless unknown: {unknown}"
        );
    }

    #[test]
    fn empty_and_unavailable_matrix_render_distinctly_in_human_and_json() {
        // A readable-but-empty source and an unreadable one must never render
        // the same: the empty state is an honest "no learned rows", the
        // unavailable state names its path-free class code -- on BOTH surfaces.
        let ledger = Path::new("/nonexistent/usage.db");

        let empty = build_report(&DoctorContext {
            capability_matrix: CapabilityMatrixSource::Empty {
                replay: Some(MatrixReplaySummary::default()),
                seed_clears: Vec::new(),
            },
            ..ctx(
                config_at(ledger),
                Some(&current_version_stamp()),
                Vec::new(),
                Vec::new(),
            )
        });
        let unavailable = build_report(&DoctorContext {
            capability_matrix: CapabilityMatrixSource::Unavailable("revision_mismatch"),
            ..ctx(
                config_at(ledger),
                Some(&current_version_stamp()),
                Vec::new(),
                Vec::new(),
            )
        });

        let empty_human = render_human(&empty).join("\n");
        let unavailable_human = render_human(&unavailable).join("\n");
        assert!(
            empty_human.contains("learned registry empty (no learned rows)"),
            "empty state line missing: {empty_human}"
        );
        assert!(
            unavailable_human.contains("learned registry unavailable (revision_mismatch)"),
            "unavailable state line missing its code: {unavailable_human}"
        );
        assert!(
            !empty_human.contains("unavailable"),
            "an honest empty must never claim to be unavailable: {empty_human}"
        );

        let empty_avail = serde_json::to_value(&empty).expect("serialize")["panels"]
            ["capability_matrix"]["availability"]
            .clone();
        let unavailable_avail = serde_json::to_value(&unavailable).expect("serialize")["panels"]
            ["capability_matrix"]["availability"]
            .clone();
        assert_eq!(empty_avail["state"], Value::from("empty"));
        assert!(
            empty_avail.get("code").is_none(),
            "an empty source carries no class code: {empty_avail}"
        );
        assert_eq!(unavailable_avail["state"], Value::from("unavailable"));
        assert_eq!(unavailable_avail["code"], Value::from("revision_mismatch"));
    }
}

/// Each sentence for a seat with no printable command that
/// `docs/CONFIGURATION.md` quotes is the one the code prints: every quoted
/// span saying a command "cannot be printed" equals one of the constants, and
/// each constant the docs describe is quoted at least once.
///
/// Mutation check: change one word of [`NO_EXACT_LOGIN_COMMAND`] -> red
/// (the docs quote no longer matches any constant).
#[test]
fn the_documented_no_command_sentences_are_the_printed_ones() {
    use crate::commands::rerun::{
        NO_EXACT_LOGIN_COMMAND_CONFIG_UNLOADED, NO_EXACT_LOGOUT_COMMAND_UNUSED_SEAT,
    };
    const CONFIGURATION_MD: &str = include_str!("../../../../../docs/CONFIGURATION.md");
    let documented = [
        NO_EXACT_LOGIN_COMMAND,
        NO_EXACT_CONFIG_PATH,
        NO_EXACT_COMMAND,
        NO_EXACT_LOGIN_COMMAND_CONFIG_UNLOADED,
        NO_EXACT_LOGOUT_COMMAND_UNUSED_SEAT,
    ];

    // Arrange: every backtick-quoted span in the docs that says so.
    let quoted: Vec<&str> = CONFIGURATION_MD
        .lines()
        .flat_map(|line| line.split('`').skip(1).step_by(2))
        .filter(|span| span.contains("cannot be printed"))
        .collect();

    // Assert
    assert!(!quoted.is_empty(), "the docs quote no such sentence");
    for span in &quoted {
        assert!(
            documented.contains(span),
            "undocumented sentence quoted: {span:?}"
        );
    }
    for sentence in documented {
        assert!(
            quoted.contains(&sentence),
            "sentence not quoted in the docs: {sentence:?}"
        );
    }
}
