//! `provider probe` and doctor read the credential store the same strict way
//! and must agree, entry by entry, on whether that entry's own login is
//! stored and still usable. Both sides run their real store reads against a
//! scratch credentials file passed by path, so no case changes the process
//! environment.

use std::path::{Path, PathBuf};

use routectl_auth::oauth::types::unix_now;
use routectl_core::ProbeOutcome;
use routectl_router::{CURRENT_CONFIG_VERSION, Finding, Status};

use super::gather::gather_context_at;
use super::sections::{section_auth, section_config, section_probe, section_seat_pools};
use super::tests::ctx;
use super::{Config, DoctorContext};
use crate::commands::probe::fixture::{Seat, seed_seats};
use crate::commands::probe::{PROBE_DEADLINE, login_hint_for, probe_finding, probe_stores_at};
use crate::local_time::LocalZone;

/// What a surface says about one entry's own seat.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum Verdict {
    Usable,
    Expired,
    NotStored,
    StoreUnknown,
    UnknownProvider,
}

const ENTRY: &str = "entry";

fn config_text(credential: &str) -> String {
    format!(
        "version = {CURRENT_CONFIG_VERSION}\n[providers.{ENTRY}]\n\
         format = \"anthropic-messages\"\nbase_url = \"https://api.anthropic.com\"\n\
         credential = \"{credential}\"\nauth = \"bearer\"\n"
    )
}

fn probe_verdict(outcome: &ProbeOutcome) -> Verdict {
    match outcome {
        ProbeOutcome::Reachable => Verdict::Usable,
        ProbeOutcome::AuthFailed(reason) if reason == "token expired" => Verdict::Expired,
        ProbeOutcome::AuthFailed(reason) if reason == "not logged in" => Verdict::NotStored,
        ProbeOutcome::Unreachable(reason) if reason == "oauth credential store unavailable" => {
            Verdict::StoreUnknown
        }
        ProbeOutcome::Unreachable(reason)
            if reason == "oauth provider is not recognized by this build" =>
        {
            Verdict::UnknownProvider
        }
        other => panic!("unexpected probe outcome {other:?}"),
    }
}

/// Doctor's config-section answer for the entry's credential reference.
fn config_verdict(config: &[Finding]) -> Verdict {
    let finding = config
        .iter()
        .find(|f| f.name == ENTRY)
        .unwrap_or_else(|| panic!("no config finding for the entry: {config:?}"));
    match finding.detail.as_str() {
        "oauth:// reference resolves" => Verdict::Usable,
        "oauth:// credential is expired" => Verdict::Expired,
        "oauth:// reference does not resolve" => Verdict::NotStored,
        "oauth credential store is unavailable" => Verdict::StoreUnknown,
        "oauth provider is not recognized by this build" => Verdict::UnknownProvider,
        other => panic!("unexpected config finding detail {other:?}"),
    }
}

/// Doctor's seat answer for the entry: presence from the seat-pools section
/// (the seat-key join), usability from the auth section's per-seat finding.
fn seat_verdict(pools: &[Finding], auth: &[Finding], seat: &str) -> Verdict {
    let row = pools
        .iter()
        .find(|f| f.name == ENTRY)
        .unwrap_or_else(|| panic!("no seat-pools row for the entry: {pools:?}"));
    if row.detail.contains("store presence unknown") {
        return Verdict::StoreUnknown;
    }
    if row.detail.contains("no stored credential") {
        return Verdict::NotStored;
    }
    let finding = auth
        .iter()
        .find(|f| f.name == seat)
        .unwrap_or_else(|| panic!("no auth finding for seat {seat}: {auth:?}"));
    match finding.status {
        Status::Pass => Verdict::Usable,
        _ => Verdict::Expired,
    }
}

/// What the scratch config folder holds for a row.
enum Store {
    /// A valid credentials file holding these seats as
    /// `(key, expired, has refresh token)`.
    Seats(&'static [(&'static str, bool, bool)]),
    /// A config folder holding no credentials file.
    NoFile,
    /// No config folder to hold a credentials file at all.
    NoConfigFolder,
    /// A credentials file readable by everyone, which the store refuses.
    TooPermissive,
    /// A credentials file that is not JSON.
    Corrupt,
}

struct Row {
    name: &'static str,
    credential: &'static str,
    seat: &'static str,
    store: Store,
    /// What `provider probe` and doctor's config and probe sections say.
    expected: Verdict,
    /// What doctor's seat-pools and auth sections say. They report the
    /// seat's presence and know no provider ids.
    expected_seat: Verdict,
}

const ROWS: &[Row] = &[
    Row {
        name: "unlabelled entry, default seat stored",
        credential: "oauth://anthropic",
        seat: "anthropic",
        store: Store::Seats(&[("anthropic", false, true)]),
        expected: Verdict::Usable,
        expected_seat: Verdict::Usable,
    },
    Row {
        name: "unlabelled entry, only a labelled seat stored",
        credential: "oauth://anthropic",
        seat: "anthropic",
        store: Store::Seats(&[("anthropic#work", false, true)]),
        expected: Verdict::NotStored,
        expected_seat: Verdict::NotStored,
    },
    Row {
        name: "labelled entry, its seat stored",
        credential: "oauth://anthropic#work",
        seat: "anthropic#work",
        store: Store::Seats(&[("anthropic#work", false, true)]),
        expected: Verdict::Usable,
        expected_seat: Verdict::Usable,
    },
    Row {
        name: "labelled entry, only the default seat stored",
        credential: "oauth://anthropic#work",
        seat: "anthropic#work",
        store: Store::Seats(&[("anthropic", false, true)]),
        expected: Verdict::NotStored,
        expected_seat: Verdict::NotStored,
    },
    Row {
        name: "expired without refresh token, a sibling seat usable",
        credential: "oauth://anthropic#work",
        seat: "anthropic#work",
        store: Store::Seats(&[
            ("anthropic#work", true, false),
            ("anthropic#home", false, true),
        ]),
        expected: Verdict::Expired,
        expected_seat: Verdict::Expired,
    },
    Row {
        name: "expired with a refresh token",
        credential: "oauth://anthropic#work",
        seat: "anthropic#work",
        store: Store::Seats(&[("anthropic#work", true, true)]),
        expected: Verdict::Usable,
        expected_seat: Verdict::Usable,
    },
    Row {
        name: "config folder present, no credentials file",
        credential: "oauth://anthropic#work",
        seat: "anthropic#work",
        store: Store::NoFile,
        expected: Verdict::NotStored,
        expected_seat: Verdict::NotStored,
    },
    Row {
        name: "unknown provider id",
        credential: "oauth://made-up#work",
        seat: "made-up#work",
        store: Store::Seats(&[("anthropic#work", false, true)]),
        expected: Verdict::UnknownProvider,
        expected_seat: Verdict::NotStored,
    },
    Row {
        name: "store unavailable: no config folder",
        credential: "oauth://anthropic#work",
        seat: "anthropic#work",
        store: Store::NoConfigFolder,
        expected: Verdict::StoreUnknown,
        expected_seat: Verdict::StoreUnknown,
    },
    Row {
        name: "credentials file unreadable: too permissive",
        credential: "oauth://anthropic#work",
        seat: "anthropic#work",
        store: Store::TooPermissive,
        expected: Verdict::StoreUnknown,
        expected_seat: Verdict::StoreUnknown,
    },
    Row {
        name: "credentials file unreadable: corrupt",
        credential: "oauth://anthropic#work",
        seat: "anthropic#work",
        store: Store::Corrupt,
        expected: Verdict::StoreUnknown,
        expected_seat: Verdict::StoreUnknown,
    },
];

/// Lay out `store` in `dir` beside a config naming `credential`. Returns the
/// config path and the credentials path both commands read, `None` when
/// there is no config folder to hold one.
fn lay_out(dir: &Path, credential: &str, store: &Store) -> (PathBuf, Option<PathBuf>) {
    let config_path = dir.join("config.toml");
    std::fs::write(&config_path, config_text(credential)).unwrap();
    let creds = dir.join("credentials.json");
    let now = unix_now();
    match store {
        Store::Seats(stored) => {
            let seats: Vec<Seat<'_>> = stored
                .iter()
                .map(|&(key, expired, refresh)| Seat {
                    key,
                    expires_at: if expired { now - 3_600 } else { now + 3_600 },
                    refresh,
                })
                .collect();
            seed_seats(&creds, &seats);
        }
        Store::NoFile => {}
        Store::NoConfigFolder => return (config_path, None),
        Store::TooPermissive => {
            seed_seats(
                &creds,
                &[Seat {
                    key: "anthropic#work",
                    expires_at: now + 3_600,
                    refresh: true,
                }],
            );
            set_mode(&creds, 0o644);
        }
        Store::Corrupt => {
            std::fs::write(&creds, b"{ not json").unwrap();
            set_mode(&creds, 0o600);
        }
    }
    (config_path, Some(creds))
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

#[cfg(not(unix))]
fn set_mode(_path: &Path, _mode: u32) {}

/// Every verdict one row produces: `provider probe`, then doctor's config,
/// seat and probe sections.
struct Verdicts {
    probe: Verdict,
    doctor_config: Verdict,
    doctor_seat: Verdict,
    doctor_probe: Verdict,
}

async fn verdicts_for(row: &Row, config_path: &Path, credentials: Option<&Path>) -> Verdicts {
    let config: Config = toml::from_str(&std::fs::read_to_string(config_path).unwrap())
        .expect("the row's config parses");
    let probe = probe_stores_at(&config, credentials, PROBE_DEADLINE)
        .await
        .expect("the composite store opens");
    let doctor: DoctorContext =
        gather_context_at(config_path, &[], &LocalZone::utc(), credentials).await;
    let (_, doctor_outcome) = doctor
        .probe_results
        .iter()
        .find(|(name, _)| name == ENTRY)
        .unwrap_or_else(|| panic!("{}: doctor probed nothing", row.name));
    Verdicts {
        probe: probe_verdict(&probe[0].1),
        doctor_config: config_verdict(&section_config(&doctor)),
        doctor_seat: seat_verdict(
            &section_seat_pools(&doctor),
            &section_auth(&doctor),
            row.seat,
        ),
        doctor_probe: probe_verdict(doctor_outcome),
    }
}

#[tokio::test]
async fn provider_probe_and_doctor_agree_on_each_entrys_own_seat() {
    for row in ROWS {
        // Arrange
        let tmp = tempfile::tempdir().unwrap();
        let (config_path, credentials) = lay_out(tmp.path(), row.credential, &row.store);

        // Act
        let verdicts = verdicts_for(row, &config_path, credentials.as_deref()).await;

        // Assert
        assert_eq!(verdicts.probe, row.expected, "{}: provider probe", row.name);
        assert_eq!(
            verdicts.doctor_config, verdicts.probe,
            "{}: doctor's config section disagrees with provider probe",
            row.name
        );
        assert_eq!(
            verdicts.doctor_probe, verdicts.probe,
            "{}: doctor's probe section disagrees with provider probe",
            row.name
        );
        assert_eq!(
            verdicts.doctor_seat, row.expected_seat,
            "{}: doctor's seat sections",
            row.name
        );
    }
}

#[test]
fn doctor_and_provider_probe_name_the_same_login_command_for_a_labelled_entry() {
    // Arrange
    let config: Config =
        toml::from_str(&config_text("oauth://anthropic#home")).expect("config parses");
    let login_config = Path::new("/srv/routectl/alt.toml");
    let outcome = ProbeOutcome::AuthFailed("not logged in".into());
    let mut doctor = ctx(config.clone(), None, Vec::new(), Vec::new());
    doctor.login_config = Some(login_config.to_path_buf());
    doctor.probe_results = vec![(ENTRY.to_string(), outcome.clone())];

    // Act
    let from_doctor = section_probe(&doctor);
    let hint = login_hint_for(&config, ENTRY, Some(login_config));
    let from_probe = probe_finding(ENTRY, &outcome, hint.as_deref());

    // Assert
    let expected = "run `routectl --config '/srv/routectl/alt.toml' login anthropic --label home` \
                    to re-authenticate this provider";
    assert_eq!(from_probe.remediation.as_deref(), Some(expected));
    assert_eq!(from_doctor[0].remediation.as_deref(), Some(expected));
}
