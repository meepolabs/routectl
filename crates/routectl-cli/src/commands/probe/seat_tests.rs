//! An `oauth://` entry's probe answers for the one seat that entry names, not
//! for the vendor as a whole.

use routectl_auth::OAuthStore;
use routectl_auth::oauth::types::unix_now;
use routectl_core::ProbeOutcome;
use routectl_router::config::PoolEntry;
use routectl_router::{Config, ProviderEntry};

use super::fixture::{Seat, seed_seats};
use super::{PROBE_DEADLINE, probe_all, render_human};
use crate::server::CompositeStore;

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
            expires_at: unix_now() + 3_600,
            refresh: true,
        }],
    );
    let store = CompositeStore::open_at(&creds).await.expect("open store");
    let seats = OAuthStore::open(&creds).await.expect("open").list().await;
    let config = two_login_pool();

    // Act
    let results = probe_all(&config, &store, Some(&seats), unix_now(), PROBE_DEADLINE).await;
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
