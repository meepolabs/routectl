//! The anthropic-api lane repairs a client `anthropic-beta` flag the upstream
//! rejects by name, with no provider-side repair of its own. A real `Router`
//! drives real `AnthropicApiProvider`s at a mock that refuses with the
//! committed Mantle capture while the flag is on the wire, and can stop
//! refusing mid-test. The providers keep the exact Anthropic host as their
//! base URL (with the mock's port) and resolve it to the mock, as in
//! production. The rejection is repaired by the router's learning engine,
//! learned once for the lane that drew it, withheld from the next request
//! before the wire, and sent again once the fact has decayed and the upstream
//! takes the flag. Nothing else on the wire changes at any step.

use std::sync::{Mutex, PoisonError};
use std::time::Instant;

use routectl_providers::anthropic_api::{
    AnthropicApiConfig, AnthropicApiProvider, AuthKind, CloakConfig,
};
use routectl_router::router::CapabilityLearnEvent;
use routectl_router::{
    CURRENT_CONFIG_VERSION, CURRENT_VOCAB_VERSION, CapabilityEventRow, CapabilityLedgerReader,
    DispatchMeta, FROZEN_CATALOG_VERSION, FROZEN_OVERLAY_REVISION, ReplayTombstone, ResolvedModel,
    beta_capability_key, parse_config, preflight_config_version,
};

use super::*;

/// The committed Mantle beta-rejection capture.
const MANTLE_FIXTURE: &str =
    include_str!("../fixtures/rejections/anthropic-api/beta-prompt-caching-scope-mantle.json");

/// The flag the capture names.
pub const REJECTED: &str = "prompt-caching-scope-2026-01-05";
/// A client flag the mock accepts.
pub const KEPT: &str = "kept-2099-01-01";

const PROVIDER: &str = "anth";
const OTHER_PROVIDER: &str = "anth2";
const MODEL_ID: &str = "claude-opus-5-5";
const OTHER_MODEL_ID: &str = "claude-sonnet-5";

/// The nickname of the lane that learns.
pub const NICKNAME: &str = "m1";
/// Another model on the learning lane's provider entry.
const OTHER_MODEL: &str = "m2";
/// The learning lane's model on another provider entry.
const OTHER_ENTRY: &str = "m3";

const LANES: [(&str, &str, &str); 3] = [
    (NICKNAME, PROVIDER, MODEL_ID),
    (OTHER_MODEL, PROVIDER, OTHER_MODEL_ID),
    (OTHER_ENTRY, OTHER_PROVIDER, MODEL_ID),
];

const DECAY_HOURS: u64 = 2;

#[derive(Clone, Copy, Debug)]
pub enum Surface {
    Complete,
    Stream,
}

pub const SURFACES: [Surface; 2] = [Surface::Complete, Surface::Stream];

/// One request as the upstream received it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WireCall {
    pub beta: String,
    pub body: Value,
}

/// What the upstream answers to a request `refuses` matches.
#[derive(Clone)]
pub struct Refusal {
    pub status: u16,
    pub body: String,
    pub refuses: fn(&WireCall) -> bool,
}

/// The status and body of a committed capture.
pub fn capture(fixture: &str) -> (u16, String) {
    let fixture: Value = serde_json::from_str(fixture).expect("fixture is JSON");
    let status = u16::try_from(fixture["status"].as_u64().expect("status")).expect("u16 status");
    let body = fixture["body"].as_str().expect("body").to_string();
    (status, body)
}

/// The capture that names [`REJECTED`], drawn while the header carries it.
pub fn beta_refusal() -> Refusal {
    let (status, body) = capture(MANTLE_FIXTURE);
    assert!(
        body.contains(&format!("`{REJECTED}`")),
        "premise: the capture names {REJECTED}"
    );
    Refusal {
        status,
        body,
        refuses: |call| call.beta.split(',').any(|flag| flag.trim() == REJECTED),
    }
}

/// Records every request; answers the current refusal to the requests it
/// matches and a Messages success, streamed when asked, to the rest.
#[derive(Clone, Default)]
struct Upstream {
    calls: Arc<Mutex<Vec<WireCall>>>,
    refusal: Arc<Mutex<Option<Refusal>>>,
}

fn locked<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Respond for Upstream {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let call = WireCall {
            beta: request
                .headers
                .get("anthropic-beta")
                .map(|v| v.to_str().expect("ascii header").to_string())
                .unwrap_or_default(),
            body: serde_json::from_slice(&request.body).expect("request body is JSON"),
        };
        locked(&self.calls).push(call.clone());
        if let Some(refusal) = locked(&self.refusal).as_ref()
            && (refusal.refuses)(&call)
        {
            return ResponseTemplate::new(refusal.status)
                .set_body_raw(refusal.body.clone(), "application/json");
        }
        if call.body["stream"] == json!(true) {
            return ResponseTemplate::new(200).set_body_raw(messages_stream(), "text/event-stream");
        }
        ResponseTemplate::new(200).set_body_json(json!({
            "id": "msg_beta_repair",
            "type": "message",
            "role": "assistant",
            "model": MODEL_ID,
            "content": [{ "type": "text", "text": "ok" }],
            "stop_reason": "end_turn",
            "usage": { "input_tokens": 3, "output_tokens": 1 }
        }))
    }
}

fn messages_stream() -> String {
    [
        json!({"type": "message_start", "message": {
            "id": "msg_beta_repair", "type": "message", "role": "assistant", "model": MODEL_ID,
            "content": [], "stop_reason": null,
            "usage": {"input_tokens": 3, "output_tokens": 1}}}),
        json!({"type": "content_block_start", "index": 0,
               "content_block": {"type": "text", "text": ""}}),
        json!({"type": "content_block_delta", "index": 0,
               "delta": {"type": "text_delta", "text": "ok"}}),
        json!({"type": "content_block_stop", "index": 0}),
        json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"},
               "usage": {"output_tokens": 1}}),
        json!({"type": "message_stop"}),
    ]
    .iter()
    .map(|event| {
        let name = event["type"].as_str().expect("event type");
        format!("event: {name}\ndata: {event}\n\n")
    })
    .collect()
}

/// A current-version config with every API-key anthropic-api lane of
/// [`LANES`], one attempt per target.
fn lane_config() -> Config {
    let mut text = format!(
        "version = {CURRENT_CONFIG_VERSION}\n\n\
         [retry]\nmax_attempts = 1\ninitial_backoff_ms = 0\njitter_ms = 0\n\n\
         [capability]\ndecay_hours = {DECAY_HOURS}\n\n"
    );
    for provider in [PROVIDER, OTHER_PROVIDER] {
        text.push_str(&format!(
            "[providers.{provider}]\n\
             format = \"anthropic-messages\"\n\
             base_url = \"https://api.anthropic.com\"\n\
             credential = \"{key_ref}\"\n\
             auth = \"x-api-key\"\n\n",
            key_ref = common::file_ref("beta-repair-test-key"),
        ));
    }
    for (nickname, provider, upstream) in LANES {
        text.push_str(&format!(
            "[models.{nickname}]\nprovider = \"{provider}\"\nupstream = \"{upstream}\"\n\n"
        ));
    }
    assert_eq!(
        preflight_config_version(&text).expect("version preflight"),
        CURRENT_CONFIG_VERSION
    );
    parse_config(&text).expect("valid test config")
}

fn egress(provider: &str, addr: std::net::SocketAddr) -> AnthropicApiProvider {
    AnthropicApiProvider::new(AnthropicApiConfig {
        id: provider.into(),
        auth: Arc::new(routectl_core::StaticToken::new("beta-repair-test-key")),
        base_url: format!("http://api.anthropic.com:{}", addr.port()),
        anthropic_version: "2023-06-01".into(),
        auth_kind: AuthKind::ApiKey,
        header_extras: Vec::new(),
        user_agent: None,
        forward_client_headers: Vec::new(),
        context_management: false,
        session_id: None,
        cloak: CloakConfig::default(),
        use_forwarded_bearer: false,
        client_identity: false,
        #[cfg(feature = "bedrock")]
        mantle: None,
    })
    .with_host_resolved_to_for_tests(addr)
}

/// A router that has learned nothing, over every lane of [`LANES`].
fn router_at(addr: std::net::SocketAddr) -> Router {
    let mut router = Router::new(Arc::new(lane_config()));
    router.install_resolved_models(
        LANES
            .iter()
            .map(|&(nickname, provider, upstream)| {
                let model = ResolvedModel::new(
                    nickname,
                    provider,
                    Arc::new(egress(provider, addr)),
                    upstream,
                );
                (nickname.to_string(), Arc::new(model))
            })
            .collect(),
    );
    router.with_capability_writes_assumed_durable_for_tests()
}

/// One learned negative as a restart reads it back from the ledger.
struct LedgerRow(CapabilityEventRow);

impl LedgerRow {
    /// `event` as persisted `age` ago.
    fn aged(event: &CapabilityLearnEvent, age: Duration) -> Self {
        let observed_at = Instant::now()
            .checked_sub(age)
            .expect("the test clock reaches back far enough");
        Self(
            CapabilityEventRow::new(
                1,
                observed_at,
                "broken".into(),
                Some("f1".into()),
                "live".into(),
                Some(event.signal_tier.as_str().into()),
                None,
                event.capability_key.clone(),
                event.state_key.clone(),
                event.provider_kind.clone(),
                FROZEN_CATALOG_VERSION,
                FROZEN_OVERLAY_REVISION,
            )
            .with_vocab_version(Some(CURRENT_VOCAB_VERSION)),
        )
    }
}

impl CapabilityLedgerReader for LedgerRow {
    fn tombstone(&self) -> Option<ReplayTombstone> {
        Some(ReplayTombstone::new(
            0,
            FROZEN_CATALOG_VERSION,
            FROZEN_OVERLAY_REVISION,
        ))
    }
    fn read_events(&self) -> Vec<CapabilityEventRow> {
        vec![self.0.clone()]
    }
}

pub struct Lane {
    pub router: Router,
    upstream: Upstream,
    server: MockServer,
}

impl Lane {
    /// Every lane of [`LANES`] over one upstream that refuses with `refusal`.
    pub async fn start(refusal: Refusal) -> Self {
        let server = MockServer::start().await;
        let upstream = Upstream::default();
        *locked(&upstream.refusal) = Some(refusal);
        Mock::given(method("POST"))
            .and(path("/v1/messages"))
            .respond_with(upstream.clone())
            .mount(&server)
            .await;
        Self {
            router: router_at(*server.address()),
            upstream,
            server,
        }
    }

    /// The upstream serves everything from here on.
    pub fn stop_refusing(&self) {
        *locked(&self.upstream.refusal) = None;
    }

    /// Replace the router with a fresh one that knows only `ledger`.
    fn restart(&mut self, ledger: &LedgerRow) {
        self.router = router_at(*self.server.address());
        let summary = self.router.rebuild_learned_from_ledger(ledger);
        assert_eq!(summary.replayed_negative, 1, "premise: the fact replays");
    }

    /// Dispatch `req`, read any stream to its end, and acknowledge what was
    /// learned the way the daemon does once the ledger row has landed.
    pub async fn send(
        &self,
        surface: Surface,
        req: ChatRequest,
    ) -> (Result<(), Error>, DispatchMeta) {
        let options = RouterOptions::default();
        let (result, meta) = match surface {
            Surface::Complete => {
                let out = self.router.complete_with_options(req, options).await;
                (out.result.map(|_| ()), out.meta)
            }
            Surface::Stream => {
                let out = self.router.stream_with_options(req, options).await;
                let result = match out.result {
                    Ok(chunks) => chunks
                        .collect::<Vec<_>>()
                        .await
                        .into_iter()
                        .try_for_each(|chunk| chunk.map(|_| ())),
                    Err(err) => Err(err),
                };
                (result, out.meta)
            }
        };
        for event in &meta.learned_capabilities {
            self.router.acknowledge_durable_field_confirmation(
                &event.state_key,
                &event.capability_key,
                &event.provider_kind,
                event.persistence_generation,
                event.incarnation,
                event.observations,
            );
        }
        (result, meta)
    }

    /// Dispatch a served two-flag request and return what it learned.
    async fn send_both_flags(&self, surface: Surface, nickname: &str) -> Vec<CapabilityLearnEvent> {
        let (result, meta) = self.send(surface, both_flags(nickname)).await;
        assert!(
            result.is_ok(),
            "{surface:?} {nickname}: the client is served: {:?}",
            result.err()
        );
        meta.learned_capabilities
    }

    /// The requests the upstream received since the last call.
    pub fn take_calls(&self) -> Vec<WireCall> {
        std::mem::take(&mut *locked(&self.upstream.calls))
    }
}

/// [`conversation`] with [`KEPT`] and [`REJECTED`] as client betas.
pub fn both_flags(nickname: &str) -> ChatRequest {
    ChatRequest {
        anthropic_beta: vec![KEPT.to_string(), REJECTED.to_string()],
        ..conversation(nickname)
    }
}

/// `first` with [`KEPT`] as its only beta, everything else as sent.
fn without_rejected(first: &WireCall) -> WireCall {
    WireCall {
        beta: KEPT.to_string(),
        body: first.body.clone(),
    }
}

/// The first call of a two-flag request, checked to carry both flags and
/// every turn the client sent.
fn first_call(surface: Surface, calls: &[WireCall]) -> WireCall {
    let first = calls.first().expect("a wire call").clone();
    assert_eq!(first.beta, [KEPT, REJECTED].join(","), "{surface:?}");
    assert_eq!(
        first.body["messages"],
        conversation_turns(),
        "{surface:?}: premise: every turn is sent",
    );
    first
}

#[tokio::test]
async fn a_mantle_beta_rejection_is_repaired_learned_and_withheld_before_the_next_send() {
    for surface in SURFACES {
        // Arrange
        let lane = Lane::start(beta_refusal()).await;

        // Act
        let learned = lane.send_both_flags(surface, NICKNAME).await;

        // Assert: the capture, then the same request without the named flag.
        let calls = lane.take_calls();
        let first = first_call(surface, &calls);
        assert_eq!(calls[1..], [without_rejected(&first)], "{surface:?}");
        let keys: Vec<&str> = learned
            .iter()
            .map(|ev| ev.capability_key.as_str())
            .collect();
        let key = beta_capability_key(REJECTED).expect("well-formed flag");
        assert_eq!(keys, vec![key.as_str()], "{surface:?}: one beta negative");
        assert_eq!(learned[0].upstream_status, 400, "{surface:?}");

        // Act: the next request on the same lane.
        let learned = lane.send_both_flags(surface, NICKNAME).await;

        // Assert: one wire call, already without the flag, nothing new learned.
        assert_eq!(lane.take_calls(), [without_rejected(&first)], "{surface:?}");
        assert!(learned.is_empty(), "{surface:?}");
    }
}

#[tokio::test]
async fn a_flag_the_upstream_takes_again_returns_after_decay_and_stays() {
    let decay = Duration::from_hours(DECAY_HOURS);
    for surface in SURFACES {
        // Arrange: the lane learned the refusal and withholds the flag.
        let mut lane = Lane::start(beta_refusal()).await;
        let learned = lane.send_both_flags(surface, NICKNAME).await;
        let first = first_call(surface, &lane.take_calls());
        lane.send_both_flags(surface, NICKNAME).await;
        assert_eq!(lane.take_calls(), [without_rejected(&first)], "{surface:?}");
        lane.stop_refusing();

        // Act / Assert: before the decay the flag stays withheld, though the
        // upstream would take it.
        lane.restart(&LedgerRow::aged(&learned[0], decay / 2));
        lane.send_both_flags(surface, NICKNAME).await;
        assert_eq!(lane.take_calls(), [without_rejected(&first)], "{surface:?}");

        // Act / Assert: past it the flag is sent, and accepted, and sent again.
        lane.restart(&LedgerRow::aged(&learned[0], decay * 2));
        for request in ["the re-check", "the request after it"] {
            lane.send_both_flags(surface, NICKNAME).await;
            assert_eq!(
                lane.take_calls(),
                std::slice::from_ref(&first),
                "{surface:?}: {request} is the client's own request",
            );
        }
    }
}

#[tokio::test]
async fn a_flag_one_lane_learned_to_withhold_is_still_sent_on_the_others() {
    // Arrange
    let lane = Lane::start(beta_refusal()).await;
    lane.send_both_flags(Surface::Complete, NICKNAME).await;
    let first = first_call(Surface::Complete, &lane.take_calls());
    lane.stop_refusing();

    for (nickname, _, upstream) in LANES {
        // Act
        lane.send_both_flags(Surface::Complete, nickname).await;

        // Assert
        let mut expected = first.clone();
        expected.body["model"] = json!(upstream);
        if nickname == NICKNAME {
            expected = without_rejected(&expected);
        }
        assert_eq!(lane.take_calls(), [expected], "{nickname}");
    }
}
