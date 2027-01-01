//! Hermetic egress pins for the region-derived AWS lanes: a provider built
//! directly through its public constructor (no config validation in
//! front of it) with a region carrying URL structure must fail before any
//! byte leaves the process.
//!
//! Each hostile region is shaped so that, interpolated unchecked into the
//! lane's host template, the parsed URL's host becomes a local tripwire
//! listener rather than the AWS endpoint. The tripwire is a raw TCP
//! socket that records every accepted connection and every byte, so it
//! observes a TLS ClientHello as readily as a plaintext request, and a
//! positive control proves it does. Nothing resolves DNS or leaves
//! loopback.

#![cfg(feature = "bedrock")]

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use routectl_core::{ChatRequest, Error, Message, MessageContent, Provider, Role, StaticToken};
use routectl_providers::anthropic_api::{
    AnthropicApiConfig, AnthropicApiProvider, AuthKind as AnthropicAuthKind, CloakConfig,
};
use routectl_providers::bedrock::auth::{ResolvedCreds, resolve};
use routectl_providers::bedrock::{BedrockApiShape, BedrockConfig, BedrockCreds, BedrockProvider};
use routectl_providers::mantle::MantleAuth;
#[cfg(feature = "openai-compat")]
use routectl_providers::openai_compat::{OpenAiCompatConfig, OpenAiCompatProvider};
#[cfg(feature = "openai-responses")]
use routectl_providers::openai_responses::{
    AuthKind as ResponsesAuthKind, OpenAiResponsesConfig, OpenAiResponsesProvider,
};
use tokio::io::AsyncReadExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

const BEARER_KEY: &str = "tripwire-bearer-key-must-not-leave";
const ACCESS_KEY: &str = "AKIATRIPWIRE00000000";
const PROMPT: &str = "tripwire-prompt-body-must-not-leave";

/// How long a wait for the tripwire goes on before the test fails.
const WAIT: Duration = Duration::from_mins(1);

/// What reached a [`Tripwire`]: the peer of every connection, and every byte
/// they sent.
#[derive(Clone, Default)]
struct Seen {
    peers: Vec<SocketAddr>,
    bytes: Vec<u8>,
}

impl Seen {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.bytes).into_owned()
    }
}

/// A loopback listener that records every connection it accepts and every
/// byte those connections send, and never answers.
struct Tripwire {
    addr: SocketAddr,
    seen: Arc<watch::Sender<Seen>>,
}

impl Tripwire {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(watch::Sender::new(Seen::default()));
        let recorder = Arc::clone(&seen);
        tokio::spawn(async move {
            while let Ok((mut socket, peer)) = listener.accept().await {
                recorder.send_modify(|seen| seen.peers.push(peer));
                let recorder = Arc::clone(&recorder);
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    while let Ok(n) = socket.read(&mut buf).await {
                        if n == 0 {
                            break;
                        }
                        recorder.send_modify(|seen| seen.bytes.extend_from_slice(&buf[..n]));
                    }
                });
            }
        });
        Self { addr, seen }
    }

    /// What the tripwire has seen once `is_met` holds for it.
    async fn seen_once(&self, is_met: impl FnMut(&Seen) -> bool) -> Seen {
        let mut seen = self.seen.subscribe();
        tokio::time::timeout(WAIT, seen.wait_for(is_met))
            .await
            .expect("the tripwire sees what the test waits for")
            .expect("the tripwire is alive")
            .clone()
    }

    /// The result of `call`, which must not connect to the tripwire. A client
    /// that did would wait for an answer that never comes.
    async fn untouched_by<T>(&self, context: &str, call: impl Future<Output = T>) -> T {
        let mut seen = self.seen.subscribe();
        tokio::select! {
            biased;
            result = call => result,
            _ = seen.wait_for(|seen| !seen.peers.is_empty()) => {
                panic!("{context}: a connection reached the tripwire")
            }
        }
    }

    /// Everything that reached the tripwire up to now. Connections are
    /// accepted in the order they were made, so once one made here is
    /// recorded, so is every earlier one.
    async fn seen_so_far(&self) -> Seen {
        let marker = TcpStream::connect(self.addr).await.unwrap();
        let marker = marker.local_addr().unwrap();
        let mut seen = self.seen_once(|seen| seen.peers.contains(&marker)).await;
        seen.peers.retain(|peer| *peer != marker);
        seen
    }

    /// Region values that redirect an unchecked host template to this
    /// listener: userinfo (`@`) moves the real host after it, and a
    /// trailing `/` or `#` detaches the template's own suffix.
    fn hostile_regions(&self) -> [String; 3] {
        [
            format!("x@{}/", self.addr),
            format!("x@{}#", self.addr),
            format!("x@{}?", self.addr),
        ]
    }

    /// Give a connection still being opened time to arrive, then assert that
    /// none did.
    async fn assert_untouched(&self, context: &str) {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let seen = self.seen_so_far().await;
        let text = seen.text();
        assert_eq!(
            seen.peers.len(),
            0,
            "{context}: a connection reached the tripwire; bytes: {text}"
        );
        assert!(!text.contains(BEARER_KEY), "{context}: bearer key leaked");
        assert!(!text.contains(ACCESS_KEY), "{context}: access key leaked");
        assert!(!text.contains(PROMPT), "{context}: request body leaked");
    }
}

fn request() -> ChatRequest {
    ChatRequest {
        model: "anthropic.claude-haiku-4-5".into(),
        messages: vec![Message {
            refusal: None,
            role: Role::User,
            content: MessageContent::Text(PROMPT.into()),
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

fn credential_shapes() -> [BedrockCreds; 2] {
    [
        BedrockCreds::BearerKey {
            key: BEARER_KEY.into(),
        },
        BedrockCreds::Static {
            access_key: ACCESS_KEY.into(),
            secret_key: "tripwire-secret-key".into(),
            session_token: Some("tripwire-session-token".into()),
        },
    ]
}

/// Credentials resolved under a canonical region, so the hostile region is
/// only ever seen by the provider under test.
async fn resolved(creds: &BedrockCreds) -> ResolvedCreds {
    resolve(creds, "us-west-2").await.unwrap()
}

fn assert_region_refusal<T: std::fmt::Debug>(result: &routectl_core::Result<T>, context: &str) {
    match result {
        Err(Error::Config(msg)) => assert!(msg.contains("region"), "{context}: {msg}"),
        other => panic!("{context}: expected a region refusal, got {other:?}"),
    }
}

fn native_provider(
    region: &str,
    creds: BedrockCreds,
    resolved: ResolvedCreds,
    shape: BedrockApiShape,
) -> routectl_core::Result<BedrockProvider> {
    BedrockProvider::new(
        BedrockConfig {
            id: "bedrock:tripwire".into(),
            region: region.into(),
            model_id: "anthropic.claude-haiku-4-5".into(),
            api_shape: shape,
            creds,
            user_agent: None,
            header_extras: Vec::new(),
        },
        resolved,
    )
}

#[tokio::test]
async fn tripwire_positive_control_observes_a_plaintext_request() {
    let tripwire = Tripwire::start().await;

    let unanswered = tokio::spawn(
        reqwest::Client::new()
            .post(format!("http://{}/probe", tripwire.addr))
            .body(PROMPT)
            .send(),
    );
    let seen = tripwire
        .seen_once(|seen| seen.text().contains(PROMPT))
        .await;
    unanswered.abort();

    assert_eq!(seen.peers.len(), 1);
}

#[tokio::test]
async fn tripwire_sees_a_connection_it_has_yet_to_accept() {
    let tripwire = Tripwire::start().await;

    // Blocking, so the tripwire's task cannot run before the check does.
    let client = std::net::TcpStream::connect(tripwire.addr).unwrap();
    let seen = tripwire.seen_so_far().await;

    assert_eq!(seen.peers, [client.local_addr().unwrap()]);
}

#[tokio::test]
async fn native_bedrock_refuses_a_host_altering_region_at_construction() {
    let tripwire = Tripwire::start().await;
    for creds in credential_shapes() {
        let canonical = native_provider(
            "us-west-2",
            creds.clone(),
            resolved(&creds).await,
            BedrockApiShape::Invoke,
        );
        assert!(canonical.is_ok(), "a canonical region must construct");
    }

    for region in tripwire.hostile_regions() {
        for creds in credential_shapes() {
            for shape in [BedrockApiShape::Invoke, BedrockApiShape::Converse] {
                let context = format!("region={region:?} creds={creds:?} shape={shape:?}");

                let provider =
                    native_provider(&region, creds.clone(), resolved(&creds).await, shape)
                        .map(|_| ());

                assert_region_refusal(&provider, &format!("construction {context}"));
            }
        }
    }

    tripwire.assert_untouched("native bedrock").await;
}

/// The mantle lanes take their host from the caller's `base_url`; a
/// library caller composing it by hand from the region reproduces the
/// unchecked template. The region still scopes signing, so the signer is
/// the boundary that must refuse. Plain `http` so that, were the signer to
/// pass, the tripwire would read the auth header in the clear.
fn hand_built_mantle_base(region: &str, vocabulary: &str) -> String {
    format!("http://bedrock-mantle.{region}.api.aws{vocabulary}")
}

fn anthropic_mantle(region: &str, resolved: ResolvedCreds) -> AnthropicApiProvider {
    AnthropicApiProvider::new(AnthropicApiConfig {
        id: "mantle:tripwire".into(),
        auth: Arc::new(StaticToken::new("")),
        base_url: hand_built_mantle_base(region, "/anthropic"),
        anthropic_version: "2023-06-01".into(),
        auth_kind: AnthropicAuthKind::ApiKey,
        header_extras: Vec::new(),
        user_agent: None,
        forward_client_headers: Vec::new(),
        context_management: false,
        session_id: None,
        cloak: CloakConfig::default(),
        use_forwarded_bearer: false,
        client_identity: false,
        mantle: Some(MantleAuth {
            region: region.into(),
            creds: resolved,
        }),
    })
}

#[cfg(feature = "openai-compat")]
fn compat_mantle(region: &str, resolved: ResolvedCreds) -> OpenAiCompatProvider {
    OpenAiCompatProvider::new(OpenAiCompatConfig {
        mantle: Some(MantleAuth {
            region: region.into(),
            creds: resolved,
        }),
        ..OpenAiCompatConfig::new(
            "mantle-compat:tripwire",
            hand_built_mantle_base(region, "/openai/v1"),
            "",
        )
    })
}

#[cfg(feature = "openai-responses")]
fn responses_mantle(region: &str, resolved: ResolvedCreds) -> OpenAiResponsesProvider {
    OpenAiResponsesProvider::new(OpenAiResponsesConfig {
        id: "mantle-responses:tripwire".into(),
        auth: Arc::new(StaticToken::new("")),
        account_id: None,
        base_url: hand_built_mantle_base(region, "/openai/v1"),
        auth_kind: ResponsesAuthKind::BedrockMantle,
        header_extras: Vec::new(),
        user_agent: None,
        session_id: None,
        installation_id: None,
        client_identity: false,
        persist_cookie_jar: true,
        mantle: Some(MantleAuth {
            region: region.into(),
            creds: resolved,
        }),
    })
}

#[tokio::test]
async fn every_mantle_lane_refuses_a_host_altering_region_before_signing() {
    let tripwire = Tripwire::start().await;

    for region in tripwire.hostile_regions() {
        for creds in credential_shapes() {
            let context = format!("region={region:?} creds={creds:?}");
            let lanes: Vec<(&str, Box<dyn Provider>)> = vec![
                (
                    "anthropic",
                    Box::new(anthropic_mantle(&region, resolved(&creds).await)),
                ),
                #[cfg(feature = "openai-compat")]
                (
                    "openai-compat",
                    Box::new(compat_mantle(&region, resolved(&creds).await)),
                ),
                #[cfg(feature = "openai-responses")]
                (
                    "openai-responses",
                    Box::new(responses_mantle(&region, resolved(&creds).await)),
                ),
            ];

            for (lane, provider) in lanes {
                let complete_context = format!("{lane} complete {context}");
                let complete = tripwire
                    .untouched_by(&complete_context, provider.complete(request()))
                    .await;
                let stream_context = format!("{lane} stream {context}");
                let stream = tripwire
                    .untouched_by(&stream_context, provider.stream(request()))
                    .await
                    .map(|_| ());

                assert_region_refusal(&complete, &complete_context);
                assert_region_refusal(&stream, &stream_context);
            }
            let count_context = format!("anthropic count_tokens {context}");
            let provider = anthropic_mantle(&region, resolved(&creds).await);
            let count = tripwire
                .untouched_by(&count_context, provider.count_tokens(request()))
                .await;
            assert_region_refusal(&count, &count_context);
        }
    }

    tripwire.assert_untouched("mantle lanes").await;
}
