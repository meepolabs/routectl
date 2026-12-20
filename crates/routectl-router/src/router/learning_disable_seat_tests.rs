//! The held seat and the request shapes the learning-disable producer rows
//! dispatch: a seat that answers each attempt as told and holds the one
//! that settles the request until the test releases it.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use futures::stream::{self, BoxStream, StreamExt};
use parking_lot::Mutex;
use routectl_core::{
    BetaAssembly, ChatChunk, ChatRequest, ChatResponse, Choice, ChunkChoice, ChunkDelta,
    ContentPart, Error, Message, MessageContent, Provider, ReasoningConfig, Result, Role,
    SystemContent, TokenCount, ToolDef,
};
use serde_json::json;
use tokio::sync::oneshot;

use super::super::Router;
#[cfg(feature = "bedrock")]
use super::FLAG;
use super::{FIELD_REJECT_BODY, MODEL, Step, WEB_SEARCH_REJECT_BODY};
use crate::config::Config;
use crate::resolved::ResolvedModel;

pub(super) type Respond = fn(&ChatRequest, usize) -> Result<()>;

/// A seat that answers each attempt through `respond`, holding the attempt
/// at position `hold_at` until the test releases it.
pub(super) struct HeldSeat {
    respond: Respond,
    response: ChatResponse,
    hold_at: usize,
    calls: AtomicUsize,
    hold: Mutex<Option<(oneshot::Sender<()>, oneshot::Receiver<()>)>>,
}

impl HeldSeat {
    pub(super) fn new(
        respond: Respond,
        response: ChatResponse,
        hold_at: usize,
    ) -> (Arc<Self>, oneshot::Receiver<()>, oneshot::Sender<()>) {
        let (reached_tx, reached_rx) = oneshot::channel();
        let (release_tx, release_rx) = oneshot::channel();
        let seat = Arc::new(Self {
            respond,
            response,
            hold_at,
            calls: AtomicUsize::new(0),
            hold: Mutex::new(Some((reached_tx, release_rx))),
        });
        (seat, reached_rx, release_tx)
    }

    async fn answer(&self, req: &ChatRequest) -> Result<()> {
        let position = self.calls.fetch_add(1, Ordering::SeqCst);
        if let Some(slot) = req.routectl_internal.beta_assembly.as_ref() {
            slot.record(BetaAssembly::new(Vec::new(), Vec::new()));
        }
        if position == self.hold_at {
            let hold = self.hold.lock().take();
            if let Some((reached, release)) = hold {
                let _ = reached.send(());
                release.await.expect("the test releases the held attempt");
            }
        }
        (self.respond)(req, position)
    }
}

#[async_trait::async_trait]
impl Provider for HeldSeat {
    fn id(&self) -> &'static str {
        "held-seat"
    }
    fn normalize_request(&self, _: &ChatRequest) -> Result<serde_json::Value> {
        Ok(json!({}))
    }
    fn normalize_response(&self, _: serde_json::Value) -> Result<ChatResponse> {
        Err(Error::normalize_response("held-seat", "unused"))
    }
    async fn complete(&self, req: ChatRequest) -> Result<ChatResponse> {
        self.answer(&req).await.map(|()| self.response.clone())
    }
    async fn stream(&self, req: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        self.answer(&req).await?;
        let chunk = ChatChunk {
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
        };
        Ok(stream::iter(vec![Ok(chunk)]).boxed())
    }
    async fn count_tokens(&self, req: ChatRequest) -> Result<TokenCount> {
        self.answer(&req).await.map(|()| TokenCount::default())
    }
}

pub(super) fn message(role: Role, content: MessageContent) -> Message {
    Message {
        role,
        content,
        reasoning: None,
        reasoning_details: vec![],
        name: None,
        tool_call_id: None,
        tool_calls: None,
        refusal: None,
        extras: serde_json::Map::new(),
    }
}

pub(super) fn response_text(text: &str) -> ChatResponse {
    ChatResponse {
        choices: vec![Choice {
            index: 0,
            message: message(Role::Assistant, MessageContent::Text(text.into())),
            finish_reason: Some("stop".into()),
            matched_stop_sequence: None,
            logprobs: None,
        }],
        ..Default::default()
    }
}

pub(super) fn router_on(toml_text: &str, wire: &str, seat: Arc<HeldSeat>) -> Router {
    let config: Config = toml::from_str(toml_text).expect("valid test toml");
    let mut router = Router::new(Arc::new(config));
    router.install_resolved_models(BTreeMap::from([(
        MODEL.to_string(),
        Arc::new(ResolvedModel::new(
            MODEL,
            "p0",
            seat as Arc<dyn Provider>,
            wire,
        )),
    )]));
    router
}

/// A replacement for `previous` with the learning switch at `enabled` and
/// every other setting unchanged, carried over and published the way the
/// reload coordinator publishes one.
pub(super) fn publish(previous: &Router, enabled: bool) -> Arc<Router> {
    let mut config = (*previous.config).clone();
    config.capability.enabled = enabled;
    let mut next = Router::new(Arc::new(config));
    next.carry_over_learned_from(previous);
    let next = Arc::new(next);
    let mut stored = None;
    next.publish_probe_incarnation_into(|published| stored = Some(published));
    stored.expect("the publication stores the router")
}

pub(super) fn reload(admitting: &Router, step: Step) -> Arc<Router> {
    match step {
        Step::Disable => publish(admitting, false),
        Step::DisableThenEnable => publish(&publish(admitting, false), true),
        Step::EnabledReload => publish(admitting, true),
    }
}

pub(super) fn reject_temperature(req: &ChatRequest, _: usize) -> Result<()> {
    if req.temperature.is_some() {
        return Err(Error::upstream("held-seat", 400, FIELD_REJECT_BODY));
    }
    Ok(())
}

pub(super) const fn serve(_: &ChatRequest, _: usize) -> Result<()> {
    Ok(())
}

pub(super) fn reject_web_search(_: &ChatRequest, _: usize) -> Result<()> {
    Err(Error::upstream_full(
        "held-seat",
        400,
        WEB_SEARCH_REJECT_BODY.to_string(),
        None,
        Some("invalid_request_error".into()),
        Some("unsupported_parameter".into()),
    ))
}

#[cfg(feature = "bedrock")]
pub(super) fn reject_flag_unless_withheld(req: &ChatRequest, _: usize) -> Result<()> {
    if req
        .routectl_internal
        .withheld_betas
        .iter()
        .any(|flag| flag == FLAG)
    {
        return Ok(());
    }
    let message = format!(
        "Unexpected value(s) `{FLAG}` for the `anthropic-beta` header. Please consult our \
         documentation at platform.claude.com/docs or try again without the header."
    );
    Err(Error::upstream_full(
        "held-seat",
        400,
        json!({ "message": message }).to_string(),
        None,
        Some("ValidationException".into()),
        None,
    ))
}

pub(super) fn carries_tool_change_block(req: &ChatRequest) -> bool {
    req.messages.iter().any(|msg| {
        matches!(&msg.content, MessageContent::Parts(parts)
            if parts.iter().any(crate::feature_keys::is_tool_change_block))
    })
}

pub(super) fn reject_tool_change_blocks(req: &ChatRequest, _: usize) -> Result<()> {
    if carries_tool_change_block(req) {
        return Err(Error::upstream_full(
            "held-seat",
            400,
            json!({ "message": crate::router::tool_change_repair::TOOL_CHANGES_REJECTION })
                .to_string(),
            None,
            Some("ValidationException".into()),
            None,
        ));
    }
    Ok(())
}

pub(super) fn anthropic_req() -> ChatRequest {
    ChatRequest {
        model: MODEL.into(),
        messages: vec![message(Role::User, MessageContent::Text("hello".into()))].into(),
        max_tokens: Some(1024),
        temperature: Some(0.5),
        ..Default::default()
    }
}

pub(super) fn thinking_req(effort: Option<&str>) -> ChatRequest {
    let mut req = anthropic_req();
    req.temperature = None;
    req.reasoning = Some(ReasoningConfig {
        effort: effort.map(str::to_string),
        max_tokens: None,
        exclude: None,
        enabled: Some(true),
    });
    req.provider_extras = effort.map(|effort| json!({"output_config": {"effort": effort}}));
    req.routectl_internal.anthropic_thinking = routectl_core::AnthropicThinking::Sent(
        routectl_core::ThinkingObject::from_client(json!({"type": "adaptive"}))
            .expect("an object builds a carrier"),
    );
    req
}

pub(super) fn tool_req() -> ChatRequest {
    ChatRequest {
        model: MODEL.into(),
        messages: vec![].into(),
        tools: Some(vec![ToolDef::Other(json!({"type": "web_search"}))]),
        ..Default::default()
    }
}

#[cfg(feature = "bedrock")]
pub(super) fn beta_req() -> ChatRequest {
    ChatRequest {
        model: MODEL.into(),
        messages: vec![].into(),
        anthropic_beta: vec![FLAG.to_string()],
        ..Default::default()
    }
}

pub(super) fn tool_change_req() -> ChatRequest {
    let parts: Vec<ContentPart> = serde_json::from_value(json!([
        {"type": "tool_addition", "tools": [{"name": "lookup"}]},
        {"type": "text", "text": "lookup is available"},
    ]))
    .expect("client blocks decode");
    ChatRequest {
        model: MODEL.into(),
        system: Some(SystemContent::Text("rules".into())),
        messages: vec![
            message(Role::User, MessageContent::Text("first".into())),
            message(Role::System, MessageContent::Parts(parts)),
            message(Role::User, MessageContent::Text("second".into())),
        ]
        .into(),
        ..Default::default()
    }
}

pub(super) fn structured_output_req() -> ChatRequest {
    ChatRequest {
        model: MODEL.into(),
        messages: vec![].into(),
        provider_extras: Some(json!({
            "output_config": {
                "format": {
                    "type": "json_schema",
                    "schema": { "type": "object", "required": ["name"] }
                }
            }
        })),
        ..Default::default()
    }
}

pub(super) fn forced_search_req() -> ChatRequest {
    ChatRequest {
        model: MODEL.into(),
        messages: vec![].into(),
        tools: Some(vec![ToolDef::Other(json!({"type": "web_search_20250305"}))]),
        tool_choice: Some(json!({"type": "any"})),
        ..Default::default()
    }
}
