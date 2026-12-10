//! An `oauth://` entry's probe answers for the one seat that entry names, not
//! for the vendor as a whole.

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use routectl_core::ProbeOutcome;
use routectl_router::config::PoolEntry;
use routectl_router::{Config, ProviderEntry};

use super::{PROBE_DEADLINE, probe_all, render_human};
use crate::server::CompositeStore;

pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

/// One stored seat: its key (`<vendor>` or `<vendor>#<label>`), when its
/// access token expires, and whether a refresh token is stored with it.
pub struct Seat<'a> {
    pub key: &'a str,
    pub expires_at: u64,
    pub refresh: bool,
}

/// Write a credentials.json holding `seats` at 0600 (the store refuses a
/// world-readable file). Every token is a made-up value.
pub fn seed_seats(path: &Path, seats: &[Seat<'_>]) {
    let providers: serde_json::Map<String, serde_json::Value> = seats
        .iter()
        .map(|seat| {
            let record = serde_json::json!({
                "access_token": "tok-not-real",
                "refresh_token": if seat.refresh { "rtok-not-real" } else { "" },
                "token_type": "Bearer",
                "expires_at_unix": seat.expires_at,
                "scopes": ["user:inference"],
                "account": { "email": "a@example.com", "account_id": "acct-x" },
                "obtained_at_unix": 0,
            });
            (seat.key.to_string(), record)
        })
        .collect();
    let file = serde_json::json!({ "schema_version": 1, "providers": providers });
    std::fs::write(path, serde_json::to_vec(&file).unwrap()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
}

/// Two entries of one vendor, each pinned to its own login, pooled together.
fn two_login_pool() -> Config {
    let mut config = Config::default();
    for label in ["work", "home"] {
        config.providers.insert(
            label.to_string(),
            ProviderEntry::anthropic_api(format!("oauth://anthropic#{label}")),
        );
    }
    config.pools.insert(
        "claude".to_string(),
        PoolEntry::new(vec!["work".to_string(), "home".to_string()]),
    );
    config
}

#[tokio::test]
async fn pool_member_without_its_own_login_fails_while_the_logged_in_member_passes() {
    // Arrange
    let dir = tempfile::tempdir().unwrap();
    let creds = dir.path().join("creds.json");
    seed_seats(
        &creds,
        &[Seat {
            key: "anthropic#work",
            expires_at: now_unix() + 3_600,
            refresh: true,
        }],
    );
    let store = CompositeStore::open_at(&creds).await.expect("open store");
    let config = two_login_pool();

    // Act
    let results = probe_all(&config, &store, PROBE_DEADLINE).await;
    let lines = render_human(&config, &results, None);

    // Assert
    assert_eq!(
        results,
        vec![
            (
                "home".to_string(),
                ProbeOutcome::AuthFailed("not logged in".to_string())
            ),
            ("work".to_string(), ProbeOutcome::Reachable),
        ]
    );
    assert_eq!(
        lines,
        vec![
            "FAIL home: not logged in".to_string(),
            "       fix: run `routectl login anthropic --label home` to re-authenticate this \
             provider"
                .to_string(),
            "PASS work: reachable".to_string(),
        ]
    );
}
