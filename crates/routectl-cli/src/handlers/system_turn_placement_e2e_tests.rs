//! Where a system or developer turn lands on the upstream wire, through the
//! real `ingress_handle`: the leading run is the system prompt, and a turn
//! sent after the conversation started stays at its position. Upstreams are
//! loopback mocks; no test leaves the host.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use axum::body::{Bytes, to_bytes};
use axum::http::{HeaderMap, HeaderValue, header};
use futures::stream::BoxStream;
use routectl_core::wire_check::{DeclaredEdit, EditKind, EditSite, Leg, WireTap};
use routectl_core::{ChatChunk, ChatRequest, ChatResponse, Provider, TokenCount};
use routectl_router::wire_check_state::WireCheckParams;
use routectl_router::{
    AliasValue, Config, ModelEntry, ProviderEntry, ResolvedModel, RetryPolicy, Router,
};
use serde_json::{Value, json};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::handlers::ingress_handle::ingress_handle;
use crate::ingress::anthropic::AnthropicIngress;
use crate::ingress::openai::OpenAiIngress;
use crate::ingress::openai_responses::ResponsesIngress;
use crate::server::AppState;

/// The request edits one attempt declared, as the wire check reads them.
pub(super) type RecordedEdits = Arc<Mutex<Vec<DeclaredEdit>>>;

/// A provider that records every request edit its attempt declared: the
/// edits riding the request from the ingress and router, then the ones the
/// inner provider declared on the attempt's tap. It hands the tap's body and
/// edits back unchanged, so the router's own check still reads them.
pub(super) struct EditRecording {
    inner: Arc<dyn Provider>,
    edits: RecordedEdits,
}

impl EditRecording {
    pub(super) fn wrap(inner: Arc<dyn Provider>) -> (Arc<dyn Provider>, RecordedEdits) {
        let edits = RecordedEdits::default();
        let recording = Self {
            inner,
            edits: Arc::clone(&edits),
        };
        (Arc::new(recording), edits)
    }

    fn record(&self, mut seen: Vec<DeclaredEdit>, tap: Option<&WireTap>) {
        if let Some(tap) = tap {
            let contents = tap.take_request();
            for edit in contents.edits(Leg::Request) {
                tap.declare(edit.clone());
                seen.push(edit.clone());
            }
            if let Some(body) = contents.request() {
                tap.deposit(body.clone());
            }
        }
        self.edits
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend(seen);
    }
}

#[async_trait::async_trait]
impl Provider for EditRecording {
    fn id(&self) -> &str {
        self.inner.id()
    }
    fn normalize_request(&self, req: &ChatRequest) -> routectl_core::Result<Value> {
        self.inner.normalize_request(req)
    }
    fn normalize_response(&self, raw: Value) -> routectl_core::Result<ChatResponse> {
        self.inner.normalize_response(raw)
    }
    async fn complete(&self, req: ChatRequest) -> routectl_core::Result<ChatResponse> {
        let declared = req.routectl_internal.declared_edits.clone();
        let tap = req.routectl_internal.wire_tap.clone();
        let out = self.inner.complete(req).await;
        self.record(declared, tap.as_ref());
        out
    }
    async fn stream(
        &self,
        req: ChatRequest,
    ) -> routectl_core::Result<BoxStream<'static, routectl_core::Result<ChatChunk>>> {
        let declared = req.routectl_internal.declared_edits.clone();
        let tap = req.routectl_internal.wire_tap.clone();
        let out = self.inner.stream(req).await;
        self.record(declared, tap.as_ref());
        out
    }
    async fn count_tokens(&self, req: ChatRequest) -> routectl_core::Result<TokenCount> {
        self.inner.count_tokens(req).await
    }
    fn replay_lane(&self) -> routectl_core::ReplayScheme {
        self.inner.replay_lane()
    }
}

/// `(site, path, kind)` of each recorded edit.
pub(super) fn recorded(edits: &RecordedEdits) -> Vec<(EditSite, String, EditKind)> {
    edits
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .map(|edit| (edit.site(), edit.path().to_string(), edit.kind()))
        .collect()
}

pub(super) const ALIAS: &str = "placement";
const NICKNAME: &str = "m";
const PROVIDER: &str = "p";
const UPSTREAM: &str = "upstream";
const NOTICE: &str = "<model_switch>now on another model</model_switch>";

#[derive(Clone, Copy, Debug)]
pub(super) enum Ingress {
    Anthropic,
    Chat,
    Responses,
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Egress {
    AnthropicApi,
    OpenAiCompat,
    OpenAiResponses,
    /// openai-responses on the ChatGPT subscription surface.
    ChatgptOauthResponses,
}

impl Egress {
    fn provider(self, base: &str) -> ProviderEntry {
        let key = crate::test_secret::file_ref("k");
        match self {
            Self::AnthropicApi => ProviderEntry::anthropic_api(key).with_base_url(base),
            Self::OpenAiCompat => ProviderEntry::openai_compat(base, key),
            Self::OpenAiResponses => ProviderEntry::openai_responses(key)
                .with_openai_responses_auth_kind(
                    routectl_providers::openai_responses::AuthKind::ApiKey,
                )
                .with_openai_responses_base_url(base),
            Self::ChatgptOauthResponses => ProviderEntry::openai_responses(key)
                .with_openai_responses_auth_kind(
                    routectl_providers::openai_responses::AuthKind::ChatgptOauth,
                )
                .with_account_id_ref(crate::test_secret::file_ref("acct-synthetic"))
                .with_openai_responses_base_url(base),
        }
    }

    fn reply(self) -> ResponseTemplate {
        if matches!(self, Self::OpenAiResponses | Self::ChatgptOauthResponses) {
            return ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(responses_stream());
        }
        ResponseTemplate::new(200).set_body_json(match self {
            Self::AnthropicApi => json!({
                "id": "msg_1", "type": "message", "role": "assistant", "model": UPSTREAM,
                "content": [{"type": "text", "text": "ok"}],
                "stop_reason": "end_turn", "stop_sequence": null,
                "usage": {"input_tokens": 3, "output_tokens": 1}}),
            Self::OpenAiCompat => json!({
                "id": "c1", "object": "chat.completion", "created": 1_700_000_000_i64,
                "model": UPSTREAM,
                "choices": [{"index": 0, "finish_reason": "stop",
                             "message": {"role": "assistant", "content": "ok"}}],
                "usage": {"prompt_tokens": 3, "completion_tokens": 1, "total_tokens": 4}}),
            Self::OpenAiResponses | Self::ChatgptOauthResponses => {
                unreachable!("answered as a stream above")
            }
        })
    }
}

/// The Responses egress reads every answer as a stream: created, the output
/// text, completed.
fn responses_stream() -> String {
    let done = json!({
        "id": "resp_1", "object": "response", "created_at": 1_700_000_000_i64,
        "status": "completed", "model": UPSTREAM,
        "output": [{"type": "message", "id": "m1", "role": "assistant", "status": "completed",
                    "content": [{"type": "output_text", "text": "ok", "annotations": []}]}],
        "usage": {"input_tokens": 3, "output_tokens": 1, "total_tokens": 4}
    });
    let mut created = done.clone();
    created["status"] = json!("in_progress");
    created["output"] = json!([]);
    let frames = [
        json!({"type": "response.created", "response": created}),
        json!({"type": "response.output_item.added", "output_index": 0,
               "item": {"type": "message", "id": "m1", "role": "assistant",
                        "status": "completed", "content": []}}),
        json!({"type": "response.content_part.added", "output_index": 0, "content_index": 0,
               "part": {"type": "output_text", "text": "", "annotations": []}}),
        json!({"type": "response.output_text.delta", "output_index": 0, "content_index": 0,
               "delta": "ok"}),
        json!({"type": "response.completed", "response": done}),
    ];
    frames
        .iter()
        .map(|data| {
            format!(
                "event: {}\ndata: {data}\n\n",
                data["type"].as_str().unwrap_or_default()
            )
        })
        .collect()
}

async fn router(egress: Egress, base: &str, cookie_jar: &Path) -> Router {
    let mut retry = RetryPolicy::default();
    retry.max_attempts = 1;
    let config = Config {
        providers: BTreeMap::from([(PROVIDER.to_string(), egress.provider(base))]),
        models: BTreeMap::from([(NICKNAME.to_string(), ModelEntry::new(PROVIDER, UPSTREAM))]),
        aliases: BTreeMap::from([(ALIAS.to_string(), AliasValue::Single(NICKNAME.to_string()))]),
        retry,
        ..Default::default()
    };
    if matches!(egress, Egress::ChatgptOauthResponses) {
        return chatgpt_oauth_router(config, base, cookie_jar, |provider| provider);
    }
    let secrets: Arc<dyn routectl_auth::SecretStore> = Arc::new(routectl_auth::MemoryStore::new());
    crate::server::build_router_from_config_with_cookie_path_for_tests(
        Arc::new(config),
        secrets,
        cookie_jar.to_path_buf(),
        false,
    )
    .await
    .expect("build router")
}

/// `config`'s router with its one model served by a real ChatGPT-OAuth
/// Responses provider aimed at `base` under a synthetic bearer, since the
/// subscription surface resolves its token from a login rather than a key.
/// `wrap` may put a layer around that provider.
fn chatgpt_oauth_router(
    config: Config,
    base: &str,
    cookie_jar: &Path,
    wrap: impl FnOnce(Arc<dyn Provider>) -> Arc<dyn Provider>,
) -> Router {
    use routectl_providers::openai_responses::{
        AuthKind, OpenAiResponsesConfig, OpenAiResponsesProvider,
    };
    let mut cfg = OpenAiResponsesConfig::new_with_auth(
        PROVIDER,
        Arc::new(routectl_core::StaticToken::new("synthetic-bearer")),
    );
    cfg.account_id = Some("acct-synthetic".into());
    cfg.base_url = base.to_string();
    cfg.auth_kind = AuthKind::ChatgptOauth;
    cfg.persist_cookie_jar = false;
    let mut router = Router::new(Arc::new(config));
    router.install_resolved_models(BTreeMap::from([(
        NICKNAME.to_string(),
        Arc::new(ResolvedModel::new(
            NICKNAME,
            PROVIDER,
            wrap(Arc::new(
                OpenAiResponsesProvider::new_with_cookie_path_for_tests(
                    cfg,
                    cookie_jar.to_path_buf(),
                ),
            )),
            UPSTREAM,
        )),
    )]));
    router
}

/// Send `body` through `ingress` to an `egress` mock and return the body the
/// upstream received.
pub(super) async fn upstream_body(ingress: Ingress, egress: Egress, body: &Value) -> Value {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(egress.reply())
        .mount(&server)
        .await;
    let cookies = tempfile::tempdir().expect("cookie scratch");
    let router = router(egress, &server.uri(), &cookies.path().join("chatgpt.json")).await;
    send(ingress, egress, &server, router, body).await
}

/// Send `body` through `ingress` to `router`, whose upstream is `server`,
/// and return the body the upstream received.
async fn send(
    ingress: Ingress,
    egress: Egress,
    server: &MockServer,
    router: Router,
    body: &Value,
) -> Value {
    let swap = Arc::new(arc_swap::ArcSwap::from_pointee(router));
    let state = AppState::for_test(swap);
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    if matches!(ingress, Ingress::Anthropic) {
        headers.insert("anthropic-version", HeaderValue::from_static("2023-06-01"));
    }
    let bytes = Bytes::from(serde_json::to_vec(body).expect("body serializes"));
    let resp = match ingress {
        Ingress::Anthropic => {
            ingress_handle(state, headers, None, Ok(bytes), AnthropicIngress).await
        }
        Ingress::Chat => ingress_handle(state, headers, None, Ok(bytes), OpenAiIngress).await,
        Ingress::Responses => {
            ingress_handle(state, headers, None, Ok(bytes), ResponsesIngress).await
        }
    };
    let status = resp.status();
    let client = to_bytes(resp.into_body(), usize::MAX)
        .await
        .expect("client body");
    assert!(
        status.is_success(),
        "{ingress:?} -> {egress:?}: {status} {}",
        String::from_utf8_lossy(&client)
    );
    let received = server.received_requests().await.expect("recording on");
    assert_eq!(received.len(), 1, "{ingress:?} -> {egress:?}");
    serde_json::from_slice(&received[0].body).expect("upstream body is JSON")
}

fn text_item(role: &str, kind: &str, text: &str) -> Value {
    json!({"type": "message", "role": role, "content": [{"type": kind, "text": text}]})
}

/// [`text_item`] with the `id` Codex puts on every item it sends.
fn codex_item(id: &str, role: &str, kind: &str, text: &str) -> Value {
    let mut item = text_item(role, kind, text);
    item["id"] = json!(id);
    item
}

/// The input Codex sends on a model switch: no `instructions`, leading
/// developer items, and a later developer notice before the next user turn.
/// Every item carries an `id`, as Codex sends it.
fn model_switch_body() -> Value {
    json!({"model": ALIAS, "max_output_tokens": 64, "input": [
        codex_item("m0", "developer", "input_text", "permissions"),
        codex_item("m1", "developer", "input_text", "environment"),
        codex_item("m2", "user", "input_text", "context"),
        codex_item("m3", "user", "input_text", "fix the test"),
        {"type": "function_call", "id": "fc_1", "call_id": "c1", "name": "shell",
         "arguments": "{}"},
        {"type": "function_call_output", "id": "fco_1", "call_id": "c1", "output": "ok"},
        codex_item("m4", "assistant", "output_text", "done"),
        codex_item("m5", "developer", "input_text", NOTICE),
        codex_item("m6", "user", "input_text", "continue"),
    ]})
}

/// `(role, text)` of every wire message whose content carries `needle`,
/// with the message's index.
fn messages_carrying(wire: &Value, needle: &str) -> Vec<(usize, String)> {
    wire["messages"]
        .as_array()
        .expect("messages array")
        .iter()
        .enumerate()
        .filter(|(_, m)| m["content"].to_string().contains(needle))
        .map(|(i, m)| (i, m["role"].as_str().unwrap_or_default().to_string()))
        .collect()
}

/// The first content block's text of each wire message, with its role.
fn roles_and_first_texts(wire: &Value) -> Vec<(String, String)> {
    wire["messages"]
        .as_array()
        .expect("messages array")
        .iter()
        .map(|m| {
            let first = match &m["content"] {
                Value::String(text) => text.clone(),
                Value::Array(blocks) => blocks
                    .first()
                    .and_then(|b| b["text"].as_str())
                    .unwrap_or_default()
                    .to_string(),
                _ => String::new(),
            };
            (m["role"].as_str().unwrap_or_default().to_string(), first)
        })
        .collect()
}

/// A wire `role: "system"` turn on the Anthropic Messages API must precede
/// an assistant turn or end the array; the notice here is followed by a
/// user turn, so its text opens that user message, unchanged.
#[tokio::test]
async fn a_later_developer_turn_opens_the_next_user_message_on_the_anthropic_api_egress() {
    // Act
    let wire = upstream_body(
        Ingress::Responses,
        Egress::AnthropicApi,
        &model_switch_body(),
    )
    .await;

    // Assert
    assert_eq!(wire["system"], json!("permissions\nenvironment"), "{wire}");
    let roles: Vec<String> = roles_and_first_texts(&wire)
        .into_iter()
        .map(|(role, _)| role)
        .collect();
    assert_eq!(
        roles,
        ["user", "user", "assistant", "user", "assistant", "user"],
        "{wire}"
    );
    assert_eq!(
        wire["messages"][5]["content"],
        json!([{"type": "text", "text": NOTICE}, {"type": "text", "text": "continue"}]),
        "the notice opens the next user message, unchanged: {wire}"
    );
    assert_eq!(
        messages_carrying(&wire, NOTICE),
        [(5, "user".to_string())],
        "{wire}"
    );
    assert!(
        !wire.to_string().contains("\"id\":\"m5\""),
        "the item id stays off the wire: {wire}"
    );
}

/// The Responses ingress keeps a developer item that carries an `id` in
/// place rather than hoist it, so the chat egress sends each leading item as
/// its own system message, and the later notice as a system message at its
/// position.
#[tokio::test]
async fn a_later_developer_turn_rides_in_place_on_the_chat_egress() {
    // Act
    let wire = upstream_body(
        Ingress::Responses,
        Egress::OpenAiCompat,
        &model_switch_body(),
    )
    .await;

    // Assert
    assert_eq!(
        wire["messages"].as_array().expect("messages array")[..2],
        [
            json!({"role": "system", "content": "permissions"}),
            json!({"role": "system", "content": "environment"}),
        ],
        "{wire}"
    );
    assert_eq!(
        messages_carrying(&wire, NOTICE),
        [(7, "system".to_string())],
        "{wire}"
    );
    assert_eq!(wire["messages"][8]["role"], "user", "{wire}");
}

/// The Chat ingress keeps a later system turn at its position, and the
/// leading turn is the whole system prompt: the chat egress sends it as a
/// system message in place, and the Anthropic egress opens the next user
/// message with its text.
#[tokio::test]
async fn a_later_chat_system_turn_rides_in_place_on_each_egress() {
    let body = json!({"model": ALIAS, "max_tokens": 64, "messages": [
        {"role": "system", "content": "rules"},
        {"role": "user", "content": "hi"},
        {"role": "assistant", "content": "hello"},
        {"role": "system", "content": NOTICE},
        {"role": "user", "content": "again"}]});
    let rows = [
        (Egress::AnthropicApi, json!("rules"), (2, "user")),
        (Egress::OpenAiCompat, Value::Null, (3, "system")),
    ];
    for (egress, system, (notice_at, role)) in rows {
        let wire = upstream_body(Ingress::Chat, egress, &body).await;

        assert_eq!(wire["system"], system, "{egress:?}: {wire}");
        assert_eq!(
            messages_carrying(&wire, NOTICE),
            [(notice_at, role.to_string())],
            "{egress:?}: {wire}"
        );
        assert_eq!(
            roles_and_first_texts(&wire)[notice_at].1,
            NOTICE,
            "{egress:?}: {wire}"
        );
    }
}

const STANDING: &str = "You are a coding agent.";
const REMINDER: &str = "<system-reminder>files changed</system-reminder>";
const TRAILING: &str = "<system-reminder>todo list is empty</system-reminder>";

/// The shape Claude Code sends: a top-level system, a system turn in the
/// middle of the conversation, a tool round trip, and a trailing system turn.
fn claude_code_body() -> Value {
    json!({"model": ALIAS, "max_tokens": 64,
    "system": [{"type": "text", "text": STANDING}],
    "messages": [
        {"role": "user", "content": [{"type": "text", "text": "fix the test"}]},
        {"role": "system", "content": [{"type": "text", "text": REMINDER}]},
        {"role": "assistant", "content": [
            {"type": "tool_use", "id": "toolu_1", "name": "shell", "input": {}}]},
        {"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "toolu_1", "content": "ok"}]},
        {"role": "system", "content": [{"type": "text", "text": TRAILING}]},
    ]})
}

fn system_turn(kind: &str, text: &str) -> Value {
    json!({"role": "system", "content": [{"type": kind, "text": text}]})
}

/// `instructions` holds only the top-level system; each system turn rides
/// `input[]` as a system message item at its position.
#[tokio::test]
async fn claude_code_system_turns_ride_in_place_on_the_responses_egress() {
    // Act
    let wire = upstream_body(
        Ingress::Anthropic,
        Egress::OpenAiResponses,
        &claude_code_body(),
    )
    .await;

    // Assert
    assert_eq!(wire["instructions"], json!(STANDING), "{wire}");
    let system_item = |text: &str| {
        let mut item = system_turn("input_text", text);
        item["type"] = json!("message");
        item
    };
    assert_eq!(
        wire["input"],
        json!([
            text_item("user", "input_text", "fix the test"),
            system_item(REMINDER),
            {"type": "function_call", "call_id": "toolu_1", "name": "shell", "arguments": "{}"},
            {"type": "function_call_output", "call_id": "toolu_1", "output": "ok"},
            system_item(TRAILING),
        ]),
        "{wire}"
    );
}

/// The leading wire system message holds only the top-level system; each
/// system turn rides as a system message at its position.
#[tokio::test]
async fn claude_code_system_turns_ride_in_place_on_the_chat_egress() {
    // Act
    let wire = upstream_body(
        Ingress::Anthropic,
        Egress::OpenAiCompat,
        &claude_code_body(),
    )
    .await;

    // Assert
    assert_eq!(
        wire["messages"],
        json!([
            {"role": "system", "content": STANDING},
            {"role": "user", "content": [{"type": "text", "text": "fix the test"}]},
            system_turn("text", REMINDER),
            {"role": "assistant", "content": null, "tool_calls": [{"id": "toolu_1",
                "type": "function", "function": {"name": "shell", "arguments": "{}"}}]},
            {"role": "tool", "tool_call_id": "toolu_1", "content": "ok"},
            system_turn("text", TRAILING),
        ]),
        "{wire}"
    );
}

const ENVIRONMENT: &str = "# Environment\nYou run in a sandbox.";

/// The Claude Code shape a ChatGPT-OAuth smoke refused: a top-level system,
/// a user turn of two text blocks, then a trailing system string.
fn claude_code_trailing_system_body(trailing: Option<&str>) -> Value {
    let mut messages = vec![json!({"role": "user", "content": [
        {"type": "text", "text": "context"},
        {"type": "text", "text": "fix the test"}]})];
    messages.extend(trailing.map(|text| json!({"role": "system", "content": text})));
    json!({"model": ALIAS, "max_tokens": 64,
           "system": [{"type": "text", "text": STANDING}],
           "messages": messages})
}

/// Send the Claude Code trailing-system shape through the Anthropic ingress
/// to a ChatGPT-OAuth target whose attempts are all admitted to the wire
/// check, returning the upstream body and every request edit declared on
/// the attempt.
async fn chatgpt_oauth_attempt(body: &Value) -> (Value, Vec<(EditSite, String, EditKind)>) {
    let egress = Egress::ChatgptOauthResponses;
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(egress.reply())
        .mount(&server)
        .await;
    let mut retry = RetryPolicy::default();
    retry.max_attempts = 1;
    let config = Config {
        providers: BTreeMap::from([(PROVIDER.to_string(), egress.provider(&server.uri()))]),
        models: BTreeMap::from([(NICKNAME.to_string(), ModelEntry::new(PROVIDER, UPSTREAM))]),
        aliases: BTreeMap::from([(ALIAS.to_string(), AliasValue::Single(NICKNAME.to_string()))]),
        retry,
        ..Default::default()
    };
    let mut edits = None;
    let cookies = tempfile::tempdir().expect("cookie scratch");
    let jar = cookies.path().join("chatgpt.json");
    let router = chatgpt_oauth_router(config, &server.uri(), &jar, |provider| {
        let (wrapped, recorded) = EditRecording::wrap(provider);
        edits = Some(recorded);
        wrapped
    })
    .with_wire_check_params(WireCheckParams::sampling_for_tests(u32::MAX, 1));
    let wire = send(Ingress::Anthropic, egress, &server, router, body).await;
    (wire, recorded(&edits.expect("the provider was wrapped")))
}

/// The ChatGPT backend refuses a `system` message in `input[]`, so the
/// trailing system turn rides at its position as `developer`, the role
/// change is declared at the client's message index, and `instructions` is
/// the same bytes with or without the turn.
#[tokio::test]
async fn a_trailing_system_turn_rides_as_developer_on_the_chatgpt_oauth_egress() {
    // Act
    let (wire, edits) =
        chatgpt_oauth_attempt(&claude_code_trailing_system_body(Some(ENVIRONMENT))).await;
    let without = upstream_body(
        Ingress::Anthropic,
        Egress::ChatgptOauthResponses,
        &claude_code_trailing_system_body(None),
    )
    .await;

    // Assert
    let input = wire["input"].as_array().expect("input array");
    assert!(
        input.iter().all(|item| item["role"] != "system"),
        "no system item reaches the ChatGPT backend: {wire}"
    );
    assert_eq!(
        wire["input"],
        json!([
            {"type": "message", "role": "user", "content": [
                {"type": "input_text", "text": "context"},
                {"type": "input_text", "text": "fix the test"}]},
            text_item("developer", "input_text", ENVIRONMENT),
        ]),
        "{wire}"
    );
    assert_eq!(wire["instructions"], json!(STANDING), "{wire}");
    assert_eq!(
        serde_json::to_vec(&wire["instructions"]).expect("serializes"),
        serde_json::to_vec(&without["instructions"]).expect("serializes"),
        "instructions must not change with the trailing turn"
    );
    let role_edits: Vec<_> = edits
        .into_iter()
        .filter(|(_, path, _)| path.ends_with("/role"))
        .collect();
    assert_eq!(
        role_edits,
        [(
            EditSite::AuthSurfaceGate,
            "/messages/1/role".to_string(),
            EditKind::Rewrite
        )]
    );
}

/// Send `body` through `ingress` to an anthropic-api OAuth seat presenting
/// the Claude Code identity to a client that is not Claude Code, so the
/// cloak relocates the client system. Every attempt is admitted to the wire
/// check; returns the upstream body and every request edit declared.
async fn cloak_seat_attempt(
    ingress: Ingress,
    body: &Value,
) -> (Value, Vec<(EditSite, String, EditKind)>) {
    use routectl_providers::anthropic_api::{AnthropicApiConfig, AnthropicApiProvider, AuthKind};

    let egress = Egress::AnthropicApi;
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(egress.reply())
        .mount(&server)
        .await;
    let mut retry = RetryPolicy::default();
    retry.max_attempts = 1;
    let entry = ProviderEntry::anthropic_api(crate::test_secret::file_ref("k"))
        .with_auth_kind(AuthKind::OauthBearer)
        .with_base_url(server.uri());
    let config = Config {
        providers: BTreeMap::from([(PROVIDER.to_string(), entry)]),
        models: BTreeMap::from([(NICKNAME.to_string(), ModelEntry::new(PROVIDER, UPSTREAM))]),
        aliases: BTreeMap::from([(ALIAS.to_string(), AliasValue::Single(NICKNAME.to_string()))]),
        retry,
        ..Default::default()
    };
    let mut cfg = AnthropicApiConfig::new_with_auth(
        PROVIDER,
        Arc::new(routectl_core::StaticToken::new("synthetic-oauth-token")),
    );
    cfg.base_url = server.uri();
    cfg.auth_kind = AuthKind::OauthBearer;
    cfg.client_identity = true;
    let (provider, edits) = EditRecording::wrap(Arc::new(AnthropicApiProvider::new(cfg)));
    let mut router = Router::new(Arc::new(config));
    router.install_resolved_models(BTreeMap::from([(
        NICKNAME.to_string(),
        Arc::new(ResolvedModel::new(NICKNAME, PROVIDER, provider, UPSTREAM)),
    )]));
    let router = router.with_wire_check_params(WireCheckParams::sampling_for_tests(u32::MAX, 1));
    let wire = send(ingress, egress, &server, router, body).await;
    (wire, recorded(&edits))
}

/// A pi-style Anthropic Messages client (no Claude Code session header):
/// a top-level system, a first exchange, then a later system turn before
/// the next user turn.
fn anthropic_client_later_system_body() -> Value {
    json!({"model": ALIAS, "max_tokens": 64,
    "system": "client rules",
    "messages": [
        {"role": "user", "content": "list the files"},
        {"role": "assistant", "content": "done"},
        {"role": "system", "content": NOTICE},
        {"role": "user", "content": "now summarize"},
    ]})
}

/// On the cloak seat for a client that is not Claude Code, a later system
/// or developer turn lands in the user message beside it: not in the
/// first-user reminder, never as a `role: "system"` message, and the edits
/// that put it there are declared at the client's message index. A Codex
/// developer item is carried there by the assembly; an Anthropic client's
/// turn rides the assembly as sent and the cloak moves it there as a
/// reminder.
#[tokio::test]
async fn a_later_system_turn_lands_beside_its_user_message_on_the_cloak_seat() {
    let reminder = |inner: &str| json!({"type": "text", "text": format!("<system-reminder>\n{inner}\n</system-reminder>")});
    let rows = [
        (
            "Codex developer item",
            Ingress::Responses,
            model_switch_body(),
            json!({"type": "text", "text": NOTICE}),
            ["/messages/7".to_string(), "/messages/8/content".to_string()],
        ),
        (
            "Anthropic client system turn",
            Ingress::Anthropic,
            anthropic_client_later_system_body(),
            reminder(NOTICE),
            ["/messages/2".to_string(), "/messages/3/content".to_string()],
        ),
    ];
    for (name, ingress, body, landed, declared_paths) in rows {
        // Act
        let (wire, edits) = cloak_seat_attempt(ingress, &body).await;

        // Assert
        let messages = wire["messages"].as_array().expect("messages array");
        assert!(
            messages.iter().all(|m| m["role"] != "system"),
            "{name}: no system message reaches the wire: {wire}"
        );
        assert!(
            !messages[0].to_string().contains("model_switch"),
            "{name}: the first-user reminder holds only the system prompt: {wire}"
        );
        let last = messages.last().expect("a last message");
        assert_eq!(last["role"], "user", "{name}: {wire}");
        assert_eq!(last["content"][0], landed, "{name}: {wire}");
        let paths: Vec<&str> = edits.iter().map(|(_, path, _)| path.as_str()).collect();
        for path in &declared_paths {
            assert!(
                paths.contains(&path.as_str()),
                "{name}: {path} is declared: {edits:?}"
            );
        }
    }
}

/// Codex beside `instructions`: the ingress keeps the leading developer item
/// in the messages, since its `id` has no place in the system prompt, so the
/// Anthropic egress places it by position. Before a user turn its text opens
/// that user message; before an assistant turn it rides in place. The wire
/// `system` is `instructions` alone either way.
#[tokio::test]
async fn a_kept_leading_developer_item_is_placed_by_position_on_the_anthropic_api_egress() {
    let rows = [
        (
            "before a user turn",
            codex_item("m1", "user", "input_text", "fix the test"),
            json!([
                {"role": "user", "content": [
                    {"type": "text", "text": "permissions"},
                    {"type": "text", "text": "fix the test"}]},
            ]),
        ),
        (
            "before an assistant turn",
            codex_item("m1", "assistant", "output_text", "on it"),
            json!([
                {"role": "system", "content": "permissions"},
                {"role": "assistant", "content": "on it"},
            ]),
        ),
    ];
    for (name, next, expected) in rows {
        // Arrange
        let body = json!({"model": ALIAS, "max_output_tokens": 64,
            "instructions": STANDING,
            "input": [codex_item("m0", "developer", "input_text", "permissions"), next]});

        // Act
        let wire = upstream_body(Ingress::Responses, Egress::AnthropicApi, &body).await;

        // Assert
        assert_eq!(wire["system"], json!(STANDING), "{name}: {wire}");
        assert_eq!(wire["messages"], expected, "{name}: {wire}");
        let roles = roles_and_first_texts(&wire);
        assert!(
            roles
                .windows(2)
                .all(|pair| !(pair[0].0 == "system" && pair[1].0 == "user")),
            "{name}: no system message precedes a user message: {wire}"
        );
    }
}
