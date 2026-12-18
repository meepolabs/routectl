//! The ChatGPT account id an `openai-responses` entry sends is account
//! metadata, never a bearer token: an explicit `oauth://` `account_id_ref`
//! reads the account id recorded for the seat it names, an omitted one reads
//! the bearer seat's, and a static reference reads its own value. The bearer
//! is resolved independently of all three.
//!
//! Each row builds its config through the factory over a real `OAuthStore`
//! on a scratch credentials file, then sends one request from the real
//! provider. The base keeps the `chatgpt.com` host; only the address dialed
//! is a loopback TLS front relaying to a mock, so nothing leaves the machine.
//!
//! Every token and account value is a distinct synthetic canary, compared by
//! equality only: no assertion message renders a header, a config or an
//! error that could carry one.

use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use routectl_auth::{MemoryStore, OAuthStore, SecretRef, SecretStore};
use routectl_core::{ChatRequest, Error, Message, MessageContent, Provider, Role};
use routectl_providers::openai_responses::{OpenAiResponsesConfig, OpenAiResponsesProvider};
use routectl_testkit::tls_front::TlsFront;
use serde_json::json;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::{BuildOptions, openai_responses_config_for};
use crate::config::ProviderEntry;

const CODEX_BASE: &str = "https://chatgpt.com/backend-api/codex";

const TOKEN_A: &str = "tok-canary-synthetic-seat-a";
const TOKEN_B: &str = "tok-canary-synthetic-seat-b";
const ACCOUNT_A: &str = "acct-canary-synthetic-seat-a";
const ACCOUNT_B: &str = "acct-canary-synthetic-seat-b";
const STATIC_TOKEN: &str = "tok-canary-synthetic-static";
const STATIC_ACCOUNT: &str = "acct-canary-synthetic-static";

const CANARIES: [&str; 6] = [
    TOKEN_A,
    TOKEN_B,
    ACCOUNT_A,
    ACCOUNT_B,
    STATIC_TOKEN,
    STATIC_ACCOUNT,
];

/// One stored seat: its access token and, when the login recorded one, its
/// account id. Far-future expiry, so no read is ever due for refresh.
fn seat(token: &str, account_id: Option<&str>) -> serde_json::Value {
    json!({
        "access_token": token,
        "refresh_token": "rtok-synthetic",
        "token_type": "Bearer",
        "expires_at_unix": 9_999_999_999_u64,
        "scopes": ["openid"],
        "account": { "email": null, "account_id": account_id },
        "obtained_at_unix": 0
    })
}

fn write_credentials(file: &Path, seats: &[(&str, serde_json::Value)]) {
    let providers: serde_json::Map<String, serde_json::Value> = seats
        .iter()
        .map(|(key, rec)| ((*key).to_string(), rec.clone()))
        .collect();
    let doc = json!({ "schema_version": 1, "providers": providers });
    std::fs::write(file, serde_json::to_vec(&doc).expect("json")).expect("write credentials");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o600)).expect("chmod");
    }
}

/// `oauth://` refs to the scratch `OAuthStore`, everything else to the
/// default resolver, as the daemon's composite store routes them.
struct SeatStore {
    oauth: OAuthStore,
    fallback: MemoryStore,
}

#[async_trait]
impl SecretStore for SeatStore {
    async fn get(&self, sr: &SecretRef) -> routectl_core::Result<String> {
        match sr {
            SecretRef::OAuth { .. } => self.oauth.get(sr).await,
            _ => self.fallback.get(sr).await,
        }
    }
    async fn set(&self, _: &SecretRef, _: &str) -> routectl_core::Result<()> {
        unreachable!("building a provider writes no secret")
    }
    async fn delete(&self, _: &SecretRef) -> routectl_core::Result<()> {
        unreachable!("building a provider deletes no secret")
    }
    async fn account_id(&self, sr: &SecretRef) -> routectl_core::Result<Option<String>> {
        match sr {
            SecretRef::OAuth { .. } => self.oauth.account_id(sr).await,
            _ => self.fallback.account_id(sr).await,
        }
    }
    async fn peek_session_id(&self, sr: &SecretRef) -> Option<String> {
        match sr {
            SecretRef::OAuth { .. } => SecretStore::peek_session_id(&self.oauth, sr).await,
            _ => None,
        }
    }
}

/// A scratch store holding `seats`; the guard keeps the file alive.
async fn store_with(
    seats: &[(&str, serde_json::Value)],
) -> (tempfile::TempDir, Arc<dyn SecretStore>) {
    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("credentials.json");
    write_credentials(&file, seats);
    let store = SeatStore {
        oauth: OAuthStore::open(&file)
            .await
            .expect("open the scratch store"),
        fallback: MemoryStore::new(),
    };
    (dir, Arc::new(store))
}

/// Seat `a` and seat `b` of the codex login, each with its own token and
/// account id.
fn two_seats() -> Vec<(&'static str, serde_json::Value)> {
    vec![
        ("codex#seat-a", seat(TOKEN_A, Some(ACCOUNT_A))),
        ("codex#seat-b", seat(TOKEN_B, Some(ACCOUNT_B))),
    ]
}

fn codex(credential: &str) -> ProviderEntry {
    ProviderEntry::openai_responses(credential).with_openai_responses_base_url(CODEX_BASE)
}

fn opts() -> BuildOptions {
    BuildOptions::new()
        .with_mint_installation_id(false)
        .with_persist_cookie_jar(false)
}

async fn config_for(
    entry: &ProviderEntry,
    store: Arc<dyn SecretStore>,
) -> routectl_core::Result<OpenAiResponsesConfig> {
    openai_responses_config_for("codex-seat", entry, store, opts()).await
}

fn completed_sse() -> String {
    let completed = json!({
        "id": "resp_account",
        "object": "response",
        "status": "completed",
        "model": "gpt-5-codex",
        "output": [{
            "type": "message",
            "id": "msg_1",
            "role": "assistant",
            "content": [{"type": "output_text", "text": "pong"}]
        }],
        "usage": {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2}
    });
    format!("data: {{\"type\":\"response.completed\",\"response\":{completed}}}\n\n")
}

fn request() -> ChatRequest {
    ChatRequest {
        model: "gpt-5-codex".into(),
        messages: vec![Message {
            refusal: None,
            role: Role::User,
            content: MessageContent::Text("ping".into()),
            reasoning: None,
            reasoning_details: vec![],
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extras: serde_json::Map::new(),
        }]
        .into(),
        max_tokens: Some(16),
        ..Default::default()
    }
}

/// The auth pair one request from `cfg`'s provider put on the wire.
struct AuthPair {
    authorization: Option<String>,
    account: Option<String>,
}

async fn send(cfg: OpenAiResponsesConfig) -> AuthPair {
    let upstream = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/backend-api/codex/responses"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(completed_sse()),
        )
        .mount(&upstream)
        .await;
    let front = TlsFront::start("chatgpt.com", *upstream.address()).await;
    let provider = OpenAiResponsesProvider::new(cfg)
        .with_host_resolved_to_and_root_ca_for_tests(front.addr, &front.ca_pem);

    let completed = provider.complete(request()).await.is_ok();

    assert!(completed, "the request completes against the local front");
    let received = upstream.received_requests().await.expect("recording on");
    assert_eq!(received.len(), 1, "exactly one request reaches the mock");
    let header = |name: &str| {
        received[0]
            .headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
    };
    AuthPair {
        authorization: header("authorization"),
        account: header("chatgpt-account-id"),
    }
}

/// One row: an entry, the bearer it must send and the account id it must
/// send with it.
struct Row {
    case: &'static str,
    entry: ProviderEntry,
    bearer: &'static str,
    account: &'static str,
}

/// Building the provider reads its cookie jar path from the environment, so
/// the rows run in a child process whose environment is built at spawn.
#[test]
fn the_account_header_carries_account_metadata_and_the_bearer_its_own_token() {
    routectl_testkit::child_process::in_child(
        module_path!(),
        "the_account_header_carries_account_metadata_and_the_bearer_its_own_token",
        &[],
        |_| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("test runtime")
                .block_on(async {
                    let rows = [
                        Row {
                            case: "explicit labelled oauth ref reads its own seat's account id",
                            entry: codex("oauth://codex#seat-a")
                                .with_account_id_ref("oauth://codex#seat-b"),
                            bearer: TOKEN_A,
                            account: ACCOUNT_B,
                        },
                        Row {
                            case: "explicit oauth ref naming the bearer's own seat",
                            entry: codex("oauth://codex#seat-a")
                                .with_account_id_ref("oauth://codex#seat-a"),
                            bearer: TOKEN_A,
                            account: ACCOUNT_A,
                        },
                        Row {
                            case: "omitted ref reads the bearer seat's account id",
                            entry: codex("oauth://codex#seat-b"),
                            bearer: TOKEN_B,
                            account: ACCOUNT_B,
                        },
                        Row {
                            case: "static file ref with a managed bearer",
                            entry: codex("oauth://codex#seat-a")
                                .with_account_id_ref(crate::test_secret::file_ref(STATIC_ACCOUNT)),
                            bearer: TOKEN_A,
                            account: STATIC_ACCOUNT,
                        },
                        Row {
                            case: "static file ref with a static bearer",
                            entry: codex(&crate::test_secret::file_ref(STATIC_TOKEN))
                                .with_account_id_ref(crate::test_secret::file_ref(STATIC_ACCOUNT)),
                            bearer: STATIC_TOKEN,
                            account: STATIC_ACCOUNT,
                        },
                    ];
                    for row in rows {
                        // Arrange
                        let (_dir, store) = store_with(&two_seats()).await;
                        let cfg = config_for(&row.entry, store).await;
                        assert!(cfg.is_ok(), "{}: the factory builds the config", row.case);

                        // Act
                        let wire = send(cfg.expect("checked above")).await;

                        // Assert
                        let expected_bearer = format!("Bearer {}", row.bearer);
                        assert!(
                            wire.authorization.as_deref() == Some(expected_bearer.as_str()),
                            "{}: authorization header mismatch",
                            row.case
                        );
                        assert!(
                            wire.account.as_deref() == Some(row.account),
                            "{}: account header mismatch",
                            row.case
                        );
                        let account_is_a_token = [TOKEN_A, TOKEN_B, STATIC_TOKEN]
                            .iter()
                            .any(|t| wire.account.as_deref() == Some(*t));
                        assert!(
                            !account_is_a_token,
                            "{}: the account header carries a token",
                            row.case
                        );
                    }
                });
        },
    );
}

/// One row whose account id is not recorded: the build is refused with a
/// configuration error instead of sending anything else, and the error names
/// the login that records it and the config alternative.
struct Missing {
    case: &'static str,
    entry: ProviderEntry,
    seats: Vec<(&'static str, serde_json::Value)>,
    login: &'static str,
    alternative: &'static str,
    withheld: Option<&'static str>,
}

#[tokio::test]
async fn a_missing_account_id_refuses_the_build_without_a_fallback_value() {
    let rows = [
        Missing {
            case: "explicit oauth ref to a seat with no recorded account id",
            entry: codex("oauth://codex#seat-a").with_account_id_ref("oauth://codex#seat-b"),
            seats: vec![
                ("codex#seat-a", seat(TOKEN_A, Some(ACCOUNT_A))),
                ("codex#seat-b", seat(TOKEN_B, None)),
            ],
            login: "`routectl login codex --label seat-b`",
            alternative: "or change `account_id_ref`",
            withheld: None,
        },
        Missing {
            case: "explicit oauth ref to a seat that is not stored",
            entry: codex("oauth://codex#seat-a").with_account_id_ref("oauth://codex#seat-b"),
            seats: vec![("codex#seat-a", seat(TOKEN_A, Some(ACCOUNT_A)))],
            login: "`routectl login codex --label seat-b`",
            alternative: "or change `account_id_ref`",
            withheld: None,
        },
        Missing {
            case: "explicit unlabelled oauth ref to the default seat",
            entry: codex("oauth://codex#seat-a").with_account_id_ref("oauth://codex"),
            seats: vec![("codex#seat-a", seat(TOKEN_A, Some(ACCOUNT_A)))],
            login: "`routectl login codex`",
            alternative: "or change `account_id_ref`",
            withheld: None,
        },
        Missing {
            case: "explicit oauth ref whose label is not one plain shell word",
            entry: codex("oauth://codex#seat-a").with_account_id_ref("oauth://codex#seat `b'"),
            seats: vec![("codex#seat-a", seat(TOKEN_A, Some(ACCOUNT_A)))],
            login: "`routectl login codex --label` with that seat's label",
            alternative: "or change `account_id_ref`",
            withheld: Some("seat `b'"),
        },
        Missing {
            case: "explicit oauth ref whose label the login flag reads as an option",
            entry: codex("oauth://codex#seat-a").with_account_id_ref("oauth://codex#-seat-b"),
            seats: vec![("codex#seat-a", seat(TOKEN_A, Some(ACCOUNT_A)))],
            login: "`routectl login codex --label` with that seat's label",
            alternative: "or change `account_id_ref`",
            withheld: Some("-seat-b"),
        },
        Missing {
            case: "omitted ref with no account id on the bearer seat",
            entry: codex("oauth://codex#seat-b"),
            seats: vec![
                ("codex#seat-a", seat(TOKEN_A, Some(ACCOUNT_A))),
                ("codex#seat-b", seat(TOKEN_B, None)),
            ],
            login: "`routectl login codex --label seat-b`",
            alternative: "or set `account_id_ref`",
            withheld: None,
        },
    ];
    for row in rows {
        // Arrange
        let (_dir, store) = store_with(&row.seats).await;

        // Act
        let built = config_for(&row.entry, store).await;

        // Assert
        let Err(err) = built else {
            panic!("{}: the build must be refused", row.case);
        };
        assert!(
            matches!(err, Error::Config(_)),
            "{}: a configuration error",
            row.case
        );
        let msg = err.to_string();
        assert!(
            msg.contains(row.login),
            "{}: the error names the seat's login",
            row.case
        );
        assert!(
            msg.contains(row.alternative),
            "{}: the error names the config alternative",
            row.case
        );
        assert!(
            row.withheld.is_none_or(|label| !msg.contains(label)),
            "{}: the error echoes a label it cannot quote",
            row.case
        );
        assert!(
            !CANARIES.iter().any(|c| msg.contains(c)),
            "{}: the error carries a credential or account value",
            row.case
        );
    }
}
