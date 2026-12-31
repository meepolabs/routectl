//! The codex client identity a token-endpoint request carries, read from the
//! bytes a loopback stand-in for the endpoint receives.

use reqwest::header::USER_AGENT;
use routectl_core::identity::codex::codex_user_agent;
use routectl_testkit::jwt::openai_access_token;
use routectl_testkit::tls_front::TlsFront;
use serde_json::json;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use super::test_support::{Arc, OAuthStore, rec_named, unix_now};
use crate::oauth::providers;

const REGION_HEADER: &str = "x-openai-internal-codex-residency";
const TOKEN_HOST: &str = "auth.openai.com";

/// The token endpoint, answering every request with `issued` as the new
/// access token.
struct Endpoint {
    server: MockServer,
    front: TlsFront,
}

impl Endpoint {
    async fn issuing(issued: &str) -> Self {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "access_token": issued,
                "refresh_token": "rtok-issued",
            })))
            .mount(&server)
            .await;
        let front = TlsFront::start(TOKEN_HOST, *server.address()).await;
        Self { server, front }
    }

    fn client(&self) -> reqwest::Client {
        let root = reqwest::Certificate::from_pem(&self.front.ca_pem).expect("a PEM root");
        reqwest::Client::builder()
            .no_proxy()
            .resolve(TOKEN_HOST, self.front.addr)
            .add_root_certificate(root)
            .build()
            .expect("build client")
    }

    /// A store whose one login is a codex login holding `access`, and whose
    /// token calls reach this endpoint.
    async fn store_with(&self, dir: &tempfile::TempDir, access: &str) -> OAuthStore {
        let file = dir.path().join("credentials.json");
        let mut store = OAuthStore::open(file).await.expect("open the store");
        Arc::get_mut(&mut store.inner).expect("unshared").http = self.client();
        store
            .write_record("codex", rec_named(access, unix_now() + 3600))
            .await
            .expect("seed the login");
        store
    }

    async fn received(&self) -> Vec<Request> {
        self.server.received_requests().await.expect("recording on")
    }
}

fn header<'a>(request: &'a Request, name: &str) -> Option<&'a str> {
    request.headers.get(name).and_then(|v| v.to_str().ok())
}

fn assert_client_identity(request: &Request, case: &str) {
    assert_eq!(
        header(request, USER_AGENT.as_str()),
        Some(codex_user_agent()),
        "{case}"
    );
    assert_eq!(
        header(request, "originator"),
        Some("codex_cli_rs"),
        "{case}"
    );
    assert_eq!(header(request, "version"), None, "{case}");
}

#[tokio::test]
async fn a_renewal_names_the_region_of_the_login_it_renews() {
    let rows = [
        (
            "data region",
            openai_access_token(&json!({"chatgpt_data_residency": "eu"})),
            Some("eu"),
        ),
        (
            "compute region",
            openai_access_token(&json!({"chatgpt_compute_residency": "jp"})),
            Some("jp"),
        ),
        (
            "control character",
            openai_access_token(&json!({"chatgpt_data_residency": "e\nu"})),
            None,
        ),
        ("no region", openai_access_token(&json!({})), None),
        ("no JWT", "opaque-token".to_string(), None),
    ];
    for (case, access, region) in rows {
        // Arrange
        let issued = openai_access_token(&json!({"chatgpt_data_residency": "renewed"}));
        let endpoint = Endpoint::issuing(&issued).await;
        let dir = tempfile::tempdir().expect("tempdir");
        let store = endpoint.store_with(&dir, &access).await;

        // Act: the second renewal is of the login the first one brought.
        for _ in 0..2 {
            let renewed = store.force_refresh("codex", None).await;
            assert!(renewed.is_ok(), "{case}: the login is renewed");
        }

        // Assert
        let received = endpoint.received().await;
        let regions: Vec<_> = received.iter().map(|r| header(r, REGION_HEADER)).collect();
        assert_eq!(regions, [region, Some("renewed")], "{case}");
        for request in &received {
            assert_client_identity(request, case);
        }
    }
}

#[tokio::test]
async fn a_sign_in_names_no_region() {
    // Arrange
    let issued = openai_access_token(&json!({"chatgpt_data_residency": "eu"}));
    let endpoint = Endpoint::issuing(&issued).await;
    let flow = providers::lookup("codex").expect("registered provider");

    // Act
    let login = flow
        .exchange_code(
            &endpoint.client(),
            "code",
            "verifier",
            "state",
            "http://localhost/cb",
        )
        .await;

    // Assert
    assert!(login.is_ok(), "the sign-in completes");
    let received = endpoint.received().await;
    assert_eq!(received.len(), 1);
    assert_eq!(header(&received[0], REGION_HEADER), None);
    assert_client_identity(&received[0], "sign-in");
}
