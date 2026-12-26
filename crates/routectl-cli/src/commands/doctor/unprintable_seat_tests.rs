//! What doctor says for a stored seat whose login command cannot be printed,
//! gathered end to end from a config file and a credentials file: the seat a
//! provider entry names, the seat none names, and a config file whose path
//! has no exact printable form, on the CLI gather and the daemon's served one.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use routectl_auth::oauth::types::unix_now;
use routectl_router::{CURRENT_CONFIG_VERSION, Config, Finding};
use routectl_testkit::ScopedEnv;

use super::{
    GatherSources, ResidentLearned, ServedInputs, ServedPrices, build_report_no_network,
    gather_context_no_network,
};
use crate::commands::pricing::PriceSnapshot;
use crate::commands::probe::fixture::{Seat, seed_seats};
use crate::commands::rerun::{
    NO_EXACT_CONFIG_PATH, NO_EXACT_LOGIN_COMMAND, NO_EXACT_LOGIN_COMMAND_CONFIG_UNLOADED,
    NO_EXACT_LOGIN_COMMAND_UNUSED_SEAT, NO_EXACT_LOGOUT_COMMAND_UNUSED_SEAT,
};
use crate::server::capability_rebuild::{WarmOutcome, WarmReport};

const NAMED_SEAT: &str = "anthropic#wo\u{200b}rk";
const UNUSED_SEAT: &str = "anthropic#pa\u{200b}st";

/// A config folder under `XDG_CONFIG_HOME` holding a config at `file_name`
/// whose one entry names `credential`, and a credentials file holding
/// `seats`, each expired with no refresh token.
struct Layout {
    _dir: tempfile::TempDir,
    _xdg: ScopedEnv,
    _config_env: ScopedEnv,
    config_path: PathBuf,
}

fn lay_out(file_name: &str, credential: &str, seats: &[&str]) -> Layout {
    lay_out_text(
        file_name,
        &format!(
            "version = {CURRENT_CONFIG_VERSION}\n[providers.anthropic-work]\n\
             format = \"anthropic-messages\"\nbase_url = \"https://api.anthropic.com\"\n\
             credential = \"{credential}\"\nauth = \"bearer\"\n"
        ),
        seats,
    )
}

/// [`lay_out`] with the config file holding `config_text` as written.
fn lay_out_text(file_name: &str, config_text: &str, seats: &[&str]) -> Layout {
    let dir = tempfile::tempdir().unwrap();
    let xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());
    let config_env = ScopedEnv::unset("ROUTECTL_CONFIG");
    let folder = dir.path().join("routectl");
    std::fs::create_dir_all(&folder).unwrap();
    let config_path = folder.join(file_name);
    std::fs::write(&config_path, config_text).unwrap();
    let expired = unix_now() - 3_600;
    let seats: Vec<Seat<'_>> = seats
        .iter()
        .map(|key| Seat {
            key,
            expires_at: expired,
            refresh: false,
        })
        .collect();
    seed_seats(&folder.join("credentials.json"), &seats);
    Layout {
        _dir: dir,
        _xdg: xdg,
        _config_env: config_env,
        config_path,
    }
}

fn served(config_path: &Path) -> GatherSources {
    let config: Config = crate::server::parse_config_only(config_path).expect("config parses");
    let usage_db_path = config.usage.db_path.clone();
    GatherSources::Served(Box::new(ServedInputs::new(
        Arc::new(config),
        ResidentLearned {
            entries: Vec::new(),
            refusal_answers: routectl_router::LearnedRefusalAnswers::default(),
            seed_clears: Vec::new(),
            now: Instant::now(),
            now_ms: 1_000,
        },
        WarmReport {
            outcome: WarmOutcome::Replayed,
            summary: None,
            loaded_rows: 0,
        },
        ServedPrices::Pinned(PriceSnapshot::default()),
        usage_db_path,
    )))
}

async fn findings(config_path: &Path, sources: GatherSources) -> Vec<Finding> {
    let ctx = gather_context_no_network(config_path, sources, &[]).await;
    build_report_no_network(&ctx).findings
}

fn remediation<'a>(findings: &'a [Finding], section: &str, seat: &str) -> &'a str {
    let shown = crate::commands::seat_report::safe(seat);
    findings
        .iter()
        .find(|f| f.section == section && f.name == shown)
        .and_then(|f| f.remediation.as_deref())
        .unwrap_or_else(|| panic!("no {section} remediation for {shown}: {findings:#?}"))
}

/// In one doctor run, a seat a provider entry names is told to correct the
/// label in that entry and log in, while a seat no entry names is told it is
/// unused and safe to leave, in the auth section and in the unused-seat
/// section alike.
///
/// Mutation check: never choose `SeatSurface::Unused` in
/// `oauth_seat_findings` -> the unused seat's auth line goes red.
#[tokio::test]
#[serial_test::serial]
async fn a_named_and_an_unused_unprintable_seat_get_their_own_sentences() {
    // Arrange
    let layout = lay_out(
        "config.toml",
        &format!("oauth://{NAMED_SEAT}"),
        &[NAMED_SEAT, UNUSED_SEAT],
    );

    // Act
    let findings = findings(&layout.config_path, GatherSources::Disk).await;

    // Assert
    assert_eq!(
        remediation(&findings, "auth", NAMED_SEAT),
        NO_EXACT_LOGIN_COMMAND
    );
    assert_eq!(
        remediation(&findings, "auth", UNUSED_SEAT),
        NO_EXACT_LOGIN_COMMAND_UNUSED_SEAT
    );
    assert_eq!(
        remediation(&findings, "seats", UNUSED_SEAT),
        NO_EXACT_LOGOUT_COMMAND_UNUSED_SEAT
    );
    let named_is_unused = findings
        .iter()
        .any(|f| f.section == "seats" && f.name == crate::commands::seat_report::safe(NAMED_SEAT));
    assert!(
        !named_is_unused,
        "the named seat is not unused: {findings:#?}"
    );
}

/// A seat whose label prints exactly, in a config file whose path does not,
/// gets the config path's sentence on the CLI gather and on the daemon's
/// served gather (the dashboard's Doctor tab) alike.
///
/// Mutation check: make `no_exact_login_sentence` always return its
/// `label_sentence` -> both rows go red.
#[tokio::test]
#[serial_test::serial]
async fn a_config_path_without_an_exact_form_gets_the_path_sentence_on_both_gathers() {
    for row in ["cli", "served"] {
        // Arrange
        let layout = lay_out(
            "my\u{200b}config.toml",
            "oauth://anthropic#work",
            &["anthropic#work"],
        );
        let sources = match row {
            "cli" => GatherSources::Disk,
            _ => served(&layout.config_path),
        };

        // Act
        let findings = findings(&layout.config_path, sources).await;

        // Assert
        assert_eq!(
            remediation(&findings, "auth", "anthropic#work"),
            NO_EXACT_CONFIG_PATH,
            "row `{row}`"
        );
    }
}

/// With a config that does not load, whether an entry names a stored seat
/// is unknown, so an unprintable seat is never called unused: its auth line
/// points to doctor once the config loads, and no unused-seat line is shown.
///
/// Mutation check: drop the `config_load_error` arm in
/// `oauth_seat_findings` -> the auth assertion goes red; drop the early
/// return in `section_seat_orphans` -> the unused-seat assertion goes red.
#[tokio::test]
#[serial_test::serial]
async fn a_config_that_does_not_load_calls_no_seat_unused() {
    // Arrange
    let layout = lay_out_text("config.toml", "version = [unterminated\n", &[NAMED_SEAT]);

    // Act
    let findings = findings(&layout.config_path, GatherSources::Disk).await;

    // Assert
    assert_eq!(
        remediation(&findings, "auth", NAMED_SEAT),
        NO_EXACT_LOGIN_COMMAND_CONFIG_UNLOADED
    );
    let seats_lines: Vec<&Finding> = findings.iter().filter(|f| f.section == "seats").collect();
    assert!(seats_lines.is_empty(), "{seats_lines:#?}");
    let unused_anywhere = findings.iter().any(|f| {
        f.remediation
            .as_deref()
            .is_some_and(|r| r.contains("no provider entry uses this seat"))
    });
    assert!(!unused_anywhere, "{findings:#?}");
}
