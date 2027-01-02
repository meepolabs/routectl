//! The mid-conversation tool-change repair end to end through the router:
//! the exact Bedrock refusal strips the blocks and retries the same target
//! once, a `tool_changes` negative is learned only when that repaired retry
//! succeeds, and a later request on the lane has the blocks stripped before
//! dispatch. A request without the blocks is never touched.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use futures::stream::{BoxStream, StreamExt};
use parking_lot::Mutex;
use routectl_core::capability::{EvidenceSource, FailurePhase, SignalTier};
use routectl_core::{
    ChatChunk, ChatRequest, ChatResponse, ChunkChoice, ChunkDelta, ContentPart, Error, Message,
    MessageContent, Provider, Result, Role, SystemContent, TokenCount,
};
use serde_json::{Value, json};

use super::{TOOL_CHANGES_REJECTION, is_tool_changes_rejection};
use crate::config::Config;
use crate::feature_keys::TOOL_CHANGES;
use crate::learned_capability::RoutingDecision;
use crate::resolved::ResolvedModel;
use crate::router::{Router, RouterOptions};

const BEDROCK_P1: &str = r#"
[retry]
max_attempts = 2
initial_backoff_ms = 0
jitter_ms = 0

[providers.p1]
format = "bedrock-invoke"
cloud = { name = "aws", region = "us-east-1" }
credential = "aws://chain"
auth = "aws-sigv4"
"#;

/// The learned lane every target the fixture router builds keys on.
const LANE: &str = "p1#anthropic.wire-model";

const BEDROCK_CAPTURE: &str = include_str!("../../tests/fixtures/bedrock_validation_capture.json");

/// What the upstream does with one call.
#[derive(Clone, Copy)]
enum Call {
    /// Refuse with the tool-change message when the call carries a block,
    /// serve it otherwise: a model that does not take tool changes.
    RefuseBlocks,
    /// Refuse with the tool-change message whatever the call carries.
    AlwaysRefuse,
}

/// The Bedrock 400 `ValidationException` for tool changes, as captured.
fn refusal() -> Error {
    Error::upstream_full(
        "p1",
        400,
        json!({ "message": TOOL_CHANGES_REJECTION }).to_string(),
        None,
        Some("ValidationException".into()),
        None,
    )
}

/// A provider that plays one behavior on every call and records the
/// request each call carried.
struct ToolChangeProvider {
    call: Call,
    calls: AtomicUsize,
    seen: Mutex<Vec<ChatRequest>>,
}

impl ToolChangeProvider {
    fn new(call: Call) -> Arc<Self> {
        Arc::new(Self {
            call,
            calls: AtomicUsize::new(0),
            seen: Mutex::new(Vec::new()),
        })
    }

    fn play(&self, req: &ChatRequest) -> Result<()> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.seen.lock().push(req.clone());
        let refuse = match self.call {
            Call::RefuseBlocks => carries_block(req),
            Call::AlwaysRefuse => true,
        };
        if refuse { Err(refusal()) } else { Ok(()) }
    }

    /// Whether each call, in order, carried a tool-change block.
    fn carried(&self) -> Vec<bool> {
        self.seen.lock().iter().map(carries_block).collect()
    }
}

fn carries_block(req: &ChatRequest) -> bool {
    req.messages.iter().any(|msg| {
        matches!(&msg.content, MessageContent::Parts(parts)
            if parts.iter().any(crate::feature_keys::is_tool_change_block))
    })
}

fn content_chunk() -> ChatChunk {
    ChatChunk {
        id: "c1".into(),
        choices: vec![ChunkChoice {
            index: 0,
            delta: ChunkDelta {
                content: Some("ok".into()),
                ..Default::default()
            },
            finish_reason: None,
            matched_stop_sequence: None,
        }],
        ..Default::default()
    }
}

#[async_trait::async_trait]
impl Provider for ToolChangeProvider {
    fn id(&self) -> &'static str {
        "p1"
    }
    fn normalize_request(&self, _: &ChatRequest) -> Result<Value> {
        Ok(json!({}))
    }
    fn normalize_response(&self, _: Value) -> Result<ChatResponse> {
        Err(Error::normalize_response("p1", "unused"))
    }
    async fn complete(&self, req: ChatRequest) -> Result<ChatResponse> {
        self.play(&req)?;
        Ok(ChatResponse {
            model: req.model,
            ..Default::default()
        })
    }
    async fn stream(&self, req: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        self.play(&req)?;
        Ok(futures::stream::iter(vec![Ok(content_chunk())]).boxed())
    }
    async fn count_tokens(&self, req: ChatRequest) -> Result<TokenCount> {
        self.play(&req)?;
        Ok(TokenCount::default())
    }
}

fn router_with(toml_text: &str, provider: Arc<dyn Provider>) -> Router {
    let config: Config = toml::from_str(toml_text).expect("valid test toml");
    let mut router = Router::new(Arc::new(config));
    let mut models: BTreeMap<String, Arc<ResolvedModel>> = BTreeMap::new();
    models.insert(
        "m1".to_string(),
        Arc::new(ResolvedModel::new(
            "m1",
            "p1",
            provider,
            "anthropic.wire-model",
        )),
    );
    router.install_resolved_models(models);
    router
}

fn turn(role: Role, content: MessageContent) -> Message {
    Message {
        refusal: None,
        role,
        content,
        reasoning: None,
        reasoning_details: vec![],
        name: None,
        tool_call_id: None,
        tool_calls: None,
        extras: serde_json::Map::new(),
    }
}

/// A top-level system and a history with, when `with_blocks`, a system turn
/// carrying a `tool_addition` block beside its text.
fn request(with_blocks: bool) -> ChatRequest {
    let parts: Vec<ContentPart> = if with_blocks {
        serde_json::from_value(json!([
            {"type": "tool_addition", "tools": [{"name": "lookup"}]},
            {"type": "text", "text": "lookup is available"},
        ]))
        .expect("client blocks decode")
    } else {
        serde_json::from_value(json!([{"type": "text", "text": "lookup is available"}]))
            .expect("client blocks decode")
    };
    ChatRequest {
        model: "m1".into(),
        system: Some(SystemContent::Text("rules".into())),
        messages: vec![
            turn(Role::User, MessageContent::Text("first".into())),
            turn(Role::System, MessageContent::Parts(parts)),
            turn(Role::User, MessageContent::Text("second".into())),
        ]
        .into(),
        ..Default::default()
    }
}

fn decision(router: &Router) -> RoutingDecision {
    router
        .learned_capabilities
        .acting_negative_for(LANE, TOOL_CHANGES, "bedrock", Instant::now())
}

/// The text the stripped system turn kept, on the call at `index`.
fn system_turn_text(provider: &ToolChangeProvider, index: usize) -> Value {
    let seen = provider.seen.lock();
    serde_json::to_value(&seen[index].messages[1].content).expect("content serializes")
}

#[tokio::test]
async fn a_repaired_retry_that_succeeds_learns_one_tool_changes_negative() {
    let provider = ToolChangeProvider::new(Call::RefuseBlocks);
    let router = router_with(BEDROCK_P1, provider.clone());

    let dispatched = router
        .complete_with_options(request(true), RouterOptions::default())
        .await;

    assert!(dispatched.result.is_ok(), "{:?}", dispatched.result.err());
    assert_eq!(provider.carried(), vec![true, false]);
    assert_eq!(
        system_turn_text(&provider, 1),
        json!([{"type": "text", "text": "lookup is available"}]),
        "the turn keeps its text; only the block goes",
    );
    let events = &dispatched.meta.learned_capabilities;
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0].state_key, LANE);
    assert_eq!(events[0].capability_key, TOOL_CHANGES);
    assert_eq!(events[0].provider_kind, "bedrock");
    assert_eq!(events[0].signal_tier, SignalTier::SelfIdentifying);
    assert_eq!(events[0].phase, FailurePhase::F1);
    assert_eq!(events[0].source, EvidenceSource::Live);
    assert!(matches!(
        decision(&router),
        RoutingDecision::RouteAway { .. }
    ));
}

#[tokio::test]
async fn a_stream_repaired_retry_that_succeeds_learns_the_negative() {
    let provider = ToolChangeProvider::new(Call::RefuseBlocks);
    let router = router_with(BEDROCK_P1, provider.clone());

    let dispatched = router
        .stream_with_options(request(true), RouterOptions::default())
        .await;

    assert!(dispatched.result.is_ok());
    assert_eq!(provider.carried(), vec![true, false]);
    assert_eq!(dispatched.meta.learned_capabilities.len(), 1);
    assert!(matches!(
        decision(&router),
        RoutingDecision::RouteAway { .. }
    ));
}

#[tokio::test]
async fn a_refused_recheck_of_the_blocks_reports_one_refused_recheck() {
    // Arrange
    let provider = ToolChangeProvider::new(Call::RefuseBlocks);
    let router = router_with(BEDROCK_P1, provider.clone());
    let send = || router.complete_with_options(request(true), RouterOptions::default());
    assert_eq!(send().await.meta.learned_capabilities.len(), 1, "premise");
    assert!(router.learned_capabilities.expire_keyed(
        LANE,
        TOOL_CHANGES,
        "bedrock",
        Instant::now()
    ));

    // Act
    let rechecked = send().await;

    // Assert
    assert_eq!(
        provider.carried(),
        vec![true, false, true, false],
        "premise: the lapsed negative was rechecked with the blocks",
    );
    let events: Vec<_> = rechecked
        .meta
        .learned_capabilities
        .iter()
        .map(|e| (e.capability_key.as_str(), e.evidence_class, e.observations))
        .collect();
    assert_eq!(
        events,
        [(
            TOOL_CHANGES,
            Some(routectl_core::capability::RECHECK_REFUSED),
            2
        )],
    );
}

#[tokio::test]
async fn a_later_request_on_the_lane_is_stripped_before_dispatch() {
    let provider = ToolChangeProvider::new(Call::RefuseBlocks);
    let router = router_with(BEDROCK_P1, provider.clone());
    let first = router
        .complete_with_options(request(true), RouterOptions::default())
        .await;
    assert!(first.result.is_ok());
    assert_eq!(provider.calls.load(Ordering::SeqCst), 2);

    let second = router
        .complete_with_options(request(true), RouterOptions::default())
        .await;

    assert!(second.result.is_ok(), "{:?}", second.result.err());
    assert_eq!(
        provider.carried(),
        vec![true, false, false],
        "the second request reaches the upstream once, already stripped",
    );
    #[cfg(feature = "bedrock")]
    assert_eq!(
        router.shown_refusal_for_tests(LANE, TOOL_CHANGES),
        ("strip", Some("removed")),
        "a status surface says what the second request met",
    );
    assert_eq!(
        system_turn_text(&provider, 2),
        json!([{"type": "text", "text": "lookup is available"}]),
    );
    assert!(second.meta.learned_capabilities.is_empty());
}

/// The InvokeModel body the real Bedrock egress sends for `req`.
#[cfg(feature = "bedrock")]
fn invoke_body(req: &ChatRequest) -> Value {
    use routectl_providers::bedrock::{
        BedrockApiShape, BedrockConfig, BedrockCreds, BedrockProvider, auth::ResolvedCreds,
    };
    let key = ["tool", "change", "test", "key"].join("-");
    let cfg = BedrockConfig {
        id: "bedrock:p1".into(),
        region: "us-east-1".into(),
        model_id: "anthropic.wire-model".into(),
        api_shape: BedrockApiShape::Invoke,
        creds: BedrockCreds::BearerKey { key: key.clone() },
        user_agent: None,
        header_extras: Vec::new(),
    };
    BedrockProvider::new(cfg, ResolvedCreds::Bearer { key })
        .expect("canonical region")
        .normalize_request(req)
        .expect("the egress builds a body")
}

#[cfg(feature = "bedrock")]
#[tokio::test]
async fn the_repaired_retry_and_the_next_request_lose_only_the_tool_change_block() {
    for streamed in [false, true] {
        let provider = ToolChangeProvider::new(Call::RefuseBlocks);
        let router = router_with(BEDROCK_P1, provider.clone());
        let mut req = request(true);
        req.routectl_internal.provenance = routectl_core::RequestProvenance::AnthropicIngress;
        req.tools = Some(
            serde_json::from_value(json!([
                {"name": "lookup", "input_schema": {"type": "object"}}
            ]))
            .expect("client tools decode"),
        );

        for _ in 0..2 {
            let served = if streamed {
                router.stream(req.clone()).await.is_ok()
            } else {
                router.complete(req.clone()).await.is_ok()
            };
            assert!(served, "streamed={streamed}");
        }

        let bodies: Vec<Value> = provider.seen.lock().iter().map(invoke_body).collect();
        let mut expected = bodies[0].clone();
        let removed = expected["messages"][1]["content"]
            .as_array_mut()
            .expect("the system turn's blocks")
            .remove(0);
        assert_eq!(removed["type"], "tool_addition", "premise: sent");
        assert_eq!(
            bodies[1..],
            [expected.clone(), expected],
            "streamed={streamed}: the retry, then the next request",
        );
    }
}

#[tokio::test]
async fn a_request_without_tool_change_blocks_is_untouched_on_a_learned_lane() {
    let provider = ToolChangeProvider::new(Call::RefuseBlocks);
    let router = router_with(BEDROCK_P1, provider.clone());
    let learned = router
        .complete_with_options(request(true), RouterOptions::default())
        .await;
    assert!(learned.result.is_ok());
    let plain = request(false);

    let dispatched = router
        .complete_with_options(plain.clone(), RouterOptions::default())
        .await;

    assert!(dispatched.result.is_ok());
    assert_eq!(provider.calls.load(Ordering::SeqCst), 3);
    let seen = provider.seen.lock();
    assert_eq!(
        serde_json::to_value(&seen[2].messages[..]).expect("serializes"),
        serde_json::to_value(&plain.messages[..]).expect("serializes"),
    );
}

#[tokio::test]
async fn a_repaired_retry_that_is_refused_again_learns_nothing() {
    let provider = ToolChangeProvider::new(Call::AlwaysRefuse);
    let router = router_with(BEDROCK_P1, provider.clone());

    let dispatched = router
        .complete_with_options(request(true), RouterOptions::default())
        .await;

    assert!(dispatched.result.is_err());
    assert_eq!(provider.carried(), vec![true, false], "one repaired retry");
    assert!(dispatched.meta.learned_capabilities.is_empty());
    assert_eq!(decision(&router), RoutingDecision::Allow);
}

#[tokio::test]
async fn the_refusal_without_blocks_on_the_attempt_proposes_no_repair() {
    let provider = ToolChangeProvider::new(Call::AlwaysRefuse);
    let router = router_with(BEDROCK_P1, provider.clone());

    let dispatched = router
        .complete_with_options(request(false), RouterOptions::default())
        .await;

    assert!(dispatched.result.is_err());
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1, "no retry");
    assert!(dispatched.meta.learned_capabilities.is_empty());
    assert_eq!(decision(&router), RoutingDecision::Allow);
}

#[tokio::test]
async fn the_learning_switch_off_repairs_and_learns_nothing() {
    let disabled = format!("{BEDROCK_P1}\n[capability]\nenabled = false\n");
    let provider = ToolChangeProvider::new(Call::RefuseBlocks);
    let router = router_with(&disabled, provider.clone());

    let dispatched = router
        .complete_with_options(request(true), RouterOptions::default())
        .await;

    assert!(dispatched.result.is_ok(), "the repair still serves");
    assert_eq!(provider.carried(), vec![true, false]);
    assert!(dispatched.meta.learned_capabilities.is_empty());
    assert!(router.learned_capabilities.is_empty());
}

#[test]
fn the_captured_canary_is_the_refusal_the_repair_reads() {
    let capture: Value = serde_json::from_str(BEDROCK_CAPTURE).expect("capture parses");
    let canary = &capture["canaries"]["tool-changes-sonnet-5"];
    let body = canary["body"].as_str().expect("body string");
    let status = u16::try_from(canary["status"].as_u64().expect("status")).expect("u16");
    let captured = Error::upstream_full(
        "p1",
        status,
        body.to_string(),
        None,
        Some(capture["lifted_type"].as_str().expect("type").to_string()),
        None,
    );
    let wrapped = Error::upstream_full(
        "p1",
        status,
        json!({"message": format!("The model returned the following errors: {TOOL_CHANGES_REJECTION}")})
            .to_string(),
        None,
        Some("ValidationException".into()),
        None,
    );
    let rows: [(&str, &str, &Error, bool); 5] = [
        ("captured canary on bedrock", "bedrock", &captured, true),
        ("one Converse wrapper", "bedrock", &wrapped, true),
        (
            "same body on anthropic-api",
            "anthropic-api",
            &captured,
            false,
        ),
        (
            "same message without the lifted type",
            "bedrock",
            &Error::upstream("p1", 400, body.to_string()),
            false,
        ),
        (
            "near-miss wording",
            "bedrock",
            &Error::upstream_full(
                "p1",
                400,
                json!({"message": "tool_addition/tool_removal is not supported for this model"})
                    .to_string(),
                None,
                Some("ValidationException".into()),
                None,
            ),
            false,
        ),
    ];
    for (name, kind, err, expected) in rows {
        assert_eq!(is_tool_changes_rejection(kind, err), expected, "{name}");
    }
}

#[test]
fn the_generic_resolver_attributes_nothing_to_the_refusal() {
    let err = refusal();
    let cf = routectl_core::failure_class::classify(&err, Some("bedrock"));

    let resolved = crate::capability_matcher::resolve_requested_capability("bedrock", &err, &cf);

    assert_eq!(
        resolved, None,
        "only a repaired success may learn tool_changes"
    );
}
