//! The shared OAuth transport client never follows a redirect, so a 3xx
//! from a token endpoint cannot replay a credential-bearing request to the
//! redirect target. In a test build it reaches no named host.

use routectl_testkit::redirect_pin::CrossHostRedirect;

use super::OAuthStore;
use super::test_support::{seat_rec, unix_now};
use crate::oauth::testing::refused_hosts;

#[tokio::test]
async fn a_renewal_in_a_test_build_resolves_no_provider_host() {
    // Arrange
    let dir = tempfile::tempdir().unwrap();
    let store = OAuthStore::open(dir.path().join("credentials.json"))
        .await
        .unwrap();
    let due = seat_rec("made-up-access", "made-up-refresh", unix_now());
    store.write_record("anthropic", due).await.unwrap();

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

#[tokio::test]
async fn shared_client_does_not_follow_a_cross_host_redirect() {
    // Arrange
    let redirect = CrossHostRedirect::start().await;
    let http = OAuthStore::build_http_client().expect("build shared client");

    // Act
    let resp = http
        .get(redirect.origin_uri())
        .send()
        .await
        .expect("origin answers");

    // Assert
    assert_eq!(resp.status(), reqwest::StatusCode::FOUND);
    redirect.assert_target_untouched().await;
}

#[tokio::test]
async fn default_client_follows_the_same_redirect() {
    // Control: the fixture does reach the target when redirects are followed.
    let redirect = CrossHostRedirect::start().await;

    let resp = reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("build default client")
        .get(redirect.origin_uri())
        .send()
        .await
        .expect("redirect is followed");

    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let target_hits = redirect
        .target
        .received_requests()
        .await
        .expect("request recording is enabled");
    assert_eq!(target_hits.len(), 1);
}
