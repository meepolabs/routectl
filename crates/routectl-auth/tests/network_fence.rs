#![cfg(feature = "oauth")]
//! An integration test links the library without `cfg(test)`, and its store
//! still sends no renewal to a provider. A loopback proxy stands in for the
//! network: a client without the fence asks it for the provider's host.

use std::io::{BufRead as _, BufReader};
use std::net::TcpListener;
use std::sync::mpsc::{Receiver, channel};

use routectl_auth::OAuthStore;
use routectl_testkit::ScopedEnv;

const TOKEN_HOST: &str = "https://platform.claude.com/";
const ASKED_FOR_IT: &str = "CONNECT platform.claude.com:443 HTTP/1.1";

/// A proxy that records the first line of each request and closes.
fn start_recording_proxy() -> (String, Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (record, recorded) = channel();
    std::thread::spawn(move || {
        for connection in listener.incoming() {
            let mut reader = BufReader::new(connection.unwrap());
            let mut line = String::new();
            let _ = reader.read_line(&mut line);
            // The close ends the client's request, so the line goes first.
            let is_heard = record.send(line.trim_end().to_owned()).is_ok();
            drop(reader);
            if !is_heard {
                break;
            }
        }
    });
    (url, recorded)
}

#[tokio::test]
#[serial_test::serial]
async fn a_renewal_from_an_integration_test_asks_for_no_provider_host() {
    // Arrange
    let (proxy, recorded) = start_recording_proxy();
    let _env = [
        ScopedEnv::set("HTTPS_PROXY", &proxy),
        ScopedEnv::set("https_proxy", &proxy),
        ScopedEnv::unset("NO_PROXY"),
        ScopedEnv::unset("no_proxy"),
    ];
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
    let asked_by_the_store: Vec<String> = recorded.try_iter().collect();
    let unfenced = reqwest::Client::new().get(TOKEN_HOST).send().await;
    let asked_without_a_fence: Vec<String> = recorded.try_iter().collect();

    // Assert
    assert!(renewed.is_err());
    assert!(unfenced.is_err());
    assert_eq!(asked_without_a_fence, [ASKED_FOR_IT], "the control");
    assert_eq!(asked_by_the_store, Vec::<String>::new());
}
