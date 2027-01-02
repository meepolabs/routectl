//! Neither the usage poll nor the renewal of a stored login can reach a vendor
//! from an integration-test build.
//!
//! Integration tests link the library without `cfg(test)`, and many boot a
//! daemon through `serve_on_listener`, which spawns the background usage poll
//! whenever a credential store opens. A fixture that stored a token for a
//! managed login and put a model on it would otherwise have that token sent
//! to the vendor once the seat came due. The poll's HTTP client is fenced in
//! every test build instead: this test fetches through the very client the
//! daemon builds and requires that both vendor hosts were refused at name
//! resolution, so the fence (not some later failure) is what stopped them.

use routectl_auth::OAuthStore;
use routectl_auth::oauth::testing::refused_hosts;
use routectl_cli::server::probe_usage_poll_fence;

#[tokio::test]
async fn the_daemon_poll_client_resolves_no_vendor_host_in_a_test_build() {
    // Act
    let probe = probe_usage_poll_fence().await;

    // Assert
    assert_eq!(
        probe.outcomes,
        vec!["transport", "transport"],
        "neither fetch may reach a vendor: {probe:?}"
    );
    for host in ["api.anthropic.com", "chatgpt.com"] {
        assert!(
            probe.refused_hosts.iter().any(|refused| refused == host),
            "{host} must be refused by the fence, not fail elsewhere: {probe:?}"
        );
    }
}

#[tokio::test]
async fn the_renewal_of_a_stored_login_resolves_no_vendor_host_in_a_test_build() {
    // Arrange
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("credentials.json");
    let file = serde_json::json!({
        "schema_version": 1,
        "providers": { "anthropic": {
            "access_token": "made-up-access",
            "refresh_token": "made-up-refresh",
            "token_type": "Bearer",
            "expires_at_unix": 1,
            "scopes": [],
            "account": { "email": null, "account_id": null },
            "obtained_at_unix": 0,
        }}
    });
    std::fs::write(&path, file.to_string()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let store = OAuthStore::open(&path).await.unwrap();

    // Act
    let renewed = store.force_refresh("anthropic", None).await;

    // Assert
    assert!(renewed.is_err());
    let refused = refused_hosts();
    assert!(
        refused.iter().any(|host| host == "platform.claude.com"),
        "{refused:?}"
    );
}
