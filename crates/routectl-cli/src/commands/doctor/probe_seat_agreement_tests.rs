//! `provider probe` and doctor read the same credential store snapshot and
//! must agree, entry by entry, on whether that entry's own login is stored
//! and still usable.

use std::path::Path;

use routectl_core::ProbeOutcome;
use routectl_router::{Config, Finding, ProviderEntry, Status};
use routectl_testkit::ScopedEnv;

use super::sections::{section_auth, section_probe, section_seat_pools};
use super::tests::ctx;
use crate::commands::probe::seat_tests::{Seat, now_unix, seed_seats};
use crate::commands::probe::{PROBE_DEADLINE, login_hint_for, probe_all, probe_finding};
use crate::server::CompositeStore;

/// What a surface says about one entry's own seat.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum Verdict {
    Usable,
    Expired,
    NotStored,
    StoreUnknown,
}

const ENTRY: &str = "entry";

fn config_for(credential: &str) -> Config {
    let mut config = Config::default();
    config.providers.insert(
        ENTRY.to_string(),
        ProviderEntry::anthropic_api(credential.to_string()),
    );
    config
}

fn probe_verdict(outcome: &ProbeOutcome) -> Verdict {
    match outcome {
        ProbeOutcome::Reachable => Verdict::Usable,
        ProbeOutcome::AuthFailed(reason) if reason == "token expired" => Verdict::Expired,
        ProbeOutcome::AuthFailed(reason) if reason == "not logged in" => Verdict::NotStored,
        ProbeOutcome::Unreachable(reason) if reason == "oauth credential store unavailable" => {
            Verdict::StoreUnknown
        }
        other => panic!("unexpected probe outcome {other:?}"),
    }
}

/// Doctor's answer for the entry: presence from the seat-pools section (the
/// seat-key join), usability from the auth section's per-seat finding.
fn doctor_verdict(pools: &[Finding], auth: &[Finding], seat: &str) -> Verdict {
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

struct Row {
    name: &'static str,
    credential: &'static str,
    seat: &'static str,
    /// The stored seats as `(key, expired, has refresh token)`; `None` when
    /// the credential store is unavailable.
    stored: Option<&'static [(&'static str, bool, bool)]>,
    expected: Verdict,
}

const ROWS: &[Row] = &[
    Row {
        name: "unlabelled entry, default seat stored",
        credential: "oauth://anthropic",
        seat: "anthropic",
        stored: Some(&[("anthropic", false, true)]),
        expected: Verdict::Usable,
    },
    Row {
        name: "unlabelled entry, only a labelled seat stored",
        credential: "oauth://anthropic",
        seat: "anthropic",
        stored: Some(&[("anthropic#work", false, true)]),
        expected: Verdict::NotStored,
    },
    Row {
        name: "labelled entry, its seat stored",
        credential: "oauth://anthropic#work",
        seat: "anthropic#work",
        stored: Some(&[("anthropic#work", false, true)]),
        expected: Verdict::Usable,
    },
    Row {
        name: "labelled entry, only the default seat stored",
        credential: "oauth://anthropic#work",
        seat: "anthropic#work",
        stored: Some(&[("anthropic", false, true)]),
        expected: Verdict::NotStored,
    },
    Row {
        name: "expired without refresh token, a sibling seat usable",
        credential: "oauth://anthropic#work",
        seat: "anthropic#work",
        stored: Some(&[
            ("anthropic#work", true, false),
            ("anthropic#home", false, true),
        ]),
        expected: Verdict::Expired,
    },
    Row {
        name: "expired with a refresh token",
        credential: "oauth://anthropic#work",
        seat: "anthropic#work",
        stored: Some(&[("anthropic#work", true, true)]),
        expected: Verdict::Usable,
    },
    Row {
        name: "store unavailable",
        credential: "oauth://anthropic#work",
        seat: "anthropic#work",
        stored: None,
        expected: Verdict::StoreUnknown,
    },
];

/// A store holding `stored`, or one with no oauth arm (no config folder).
async fn store_for(dir: &Path, stored: Option<&[(&str, bool, bool)]>, now: u64) -> CompositeStore {
    let Some(stored) = stored else {
        let _xdg = ScopedEnv::unset("XDG_CONFIG_HOME");
        let _home = ScopedEnv::unset("HOME");
        let store = CompositeStore::open_default().await.expect("open store");
        assert!(store.oauth().is_none(), "the oauth arm must be absent");
        return store;
    };
    let seats: Vec<Seat<'_>> = stored
        .iter()
        .map(|&(key, expired, refresh)| Seat {
            key,
            expires_at: if expired { now - 3_600 } else { now + 3_600 },
            refresh,
        })
        .collect();
    let creds = dir.join("creds.json");
    seed_seats(&creds, &seats);
    CompositeStore::open_at(&creds).await.expect("open store")
}

#[tokio::test]
#[serial_test::serial]
async fn provider_probe_and_doctor_agree_on_each_entrys_own_seat() {
    for row in ROWS {
        // Arrange
        let dir = tempfile::tempdir().unwrap();
        let now = now_unix();
        let store = store_for(dir.path(), row.stored, now).await;
        let config = config_for(row.credential);
        let mut doctor = ctx(config.clone(), None, Vec::new(), Vec::new());
        doctor.now_unix = now;
        match store.oauth() {
            Some(oauth) => doctor.seats = oauth.list().await,
            None => doctor.auth_store_error = Some("credential store unavailable".to_string()),
        }

        // Act
        let results = probe_all(&config, &store, PROBE_DEADLINE).await;
        let pools = section_seat_pools(&doctor);
        let auth = section_auth(&doctor);

        // Assert
        let probe = probe_verdict(&results[0].1);
        assert_eq!(probe, row.expected, "{}: provider probe", row.name);
        assert_eq!(
            doctor_verdict(&pools, &auth, row.seat),
            probe,
            "{}: doctor disagrees with provider probe",
            row.name
        );
    }
}

#[test]
fn doctor_and_provider_probe_name_the_same_login_command_for_a_labelled_entry() {
    // Arrange
    let config = config_for("oauth://anthropic#home");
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
