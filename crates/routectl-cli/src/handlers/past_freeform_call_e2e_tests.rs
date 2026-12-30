//! A Chat client's past freeform tool call
//! (`{"type": "custom", "custom": {"name", "input"}}`) reaches a Chat upstream
//! as written, and a target of any other format refuses the request before
//! dialing. The cases run a real ingress, router and provider against
//! loopback stubs, and read the bodies the stubs received and the bytes the
//! client got; the one on drop counts builds each provider's request directly.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::body::{Bytes, to_bytes};
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use routectl_core::{ChatRequest, Provider, RefusalReason, RequestObservation, RequestProvenance};
use routectl_providers::anthropic_api::{AnthropicApiConfig, AnthropicApiProvider};
use routectl_providers::bedrock::{
    BedrockApiShape, BedrockConfig, BedrockCreds, BedrockProvider, auth,
};
use routectl_providers::gemini::{GeminiConfig, GeminiProvider};
use routectl_providers::openai_compat::{OpenAiCompatConfig, OpenAiCompatProvider};
use routectl_providers::openai_responses::{
    AuthKind, OpenAiResponsesConfig, OpenAiResponsesProvider,
};
use routectl_router::{CURRENT_CONFIG_VERSION, ResolvedModel, Router, parse_config};
use serde_json::{Value, json};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::handlers::ingress_handle::ingress_handle;
use crate::handlers::messages_count_tokens::count_tokens;
use crate::ingress::anthropic::AnthropicIngress;
use crate::ingress::openai::OpenAiIngress;
use crate::ingress::openai_responses::ResponsesIngress;
use crate::server::AppState;

const REGION: &str = "us-east-1";
const DETAIL: &str = "upstream error (HTTP 400): routectl refused the request before egress: a past \
                      freeform tool call cannot be sent in this provider's format";

// ---------------------------------------------------------------------------
// Targets
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Target {
    Compat,
    Anthropic,
    Invoke,
    Converse,
    Gemini,
    Responses(AuthKind),
}

const API_KEY_RESPONSES: Target = Target::Responses(AuthKind::ApiKey);

const NOT_CHAT: [Target; 7] = [
    Target::Anthropic,
    Target::Invoke,
    Target::Converse,
    Target::Gemini,
    API_KEY_RESPONSES,
    Target::Responses(AuthKind::ChatgptOauth),
    Target::Responses(AuthKind::BedrockMantle),
];

impl Target {
    pub(super) const fn upstream(self) -> &'static str {
        match self {
            Self::Compat => "chat-model",
            Self::Anthropic => "claude-haiku-4-5",
            Self::Invoke | Self::Converse => "us.anthropic.claude-sonnet-4-5",
            Self::Gemini => "gemini-2.5-pro",
            Self::Responses(_) => "responses-model",
        }
    }

    const fn lane(self) -> &'static str {
        match self {
            Self::Compat => "chat->openai-compat",
            Self::Anthropic => "chat->anthropic-api",
            Self::Invoke => "chat->bedrock-invoke",
            Self::Converse => "chat->bedrock-converse",
            Self::Gemini => "chat->gemini",
            Self::Responses(_) => "chat->openai-responses",
        }
    }

    /// The lane this target's translation counters use.
    pub(super) const fn drop_lane(self) -> &'static str {
        match self {
            Self::Compat => "openai-compat",
            Self::Anthropic => "anthropic",
            Self::Invoke => "bedrock-invoke",
            Self::Converse => "bedrock-converse",
            Self::Gemini => "gemini",
            Self::Responses(_) => "openai-responses",
        }
    }

    pub(super) fn provider_toml(self, base: &str) -> String {
        let (format, auth) = match self {
            Self::Compat => ("openai-chat", "bearer"),
            Self::Anthropic => ("anthropic-messages", "x-api-key"),
            Self::Gemini => ("gemini", "x-goog-api-key"),
            Self::Responses(_) => ("openai-responses", "bearer"),
            Self::Invoke => ("bedrock-invoke", "bearer"),
            Self::Converse => ("bedrock-converse", "bearer"),
        };
        let carrier = if matches!(self, Self::Invoke | Self::Converse) {
            format!("cloud = {{ name = \"aws\", region = \"{REGION}\" }}")
        } else {
            format!("base_url = \"{base}\"")
        };
        format!(
            "format = \"{format}\"\n{carrier}\ncredential = \"{}\"\nauth = \"{auth}\"\n\
             circuit_failures = 1\n",
            crate::test_secret::file_ref("k")
        )
    }

    pub(super) async fn provider(self, id: &str, base: &str) -> Arc<dyn Provider> {
        match self {
            Self::Compat => Arc::new(OpenAiCompatProvider::new(OpenAiCompatConfig::new(
                id, base, "k",
            ))),
            Self::Anthropic => {
                let mut cfg = AnthropicApiConfig::new(id, "k");
                cfg.base_url = base.to_string();
                Arc::new(AnthropicApiProvider::new(cfg))
            }
            Self::Gemini => {
                let mut cfg = GeminiConfig::new(id, "k");
                cfg.base_url = base.to_string();
                Arc::new(GeminiProvider::new(cfg))
            }
            Self::Responses(auth_kind) => {
                let mut cfg = OpenAiResponsesConfig::new(id, "k");
                cfg.base_url = base.to_string();
                cfg.auth_kind = auth_kind;
                cfg.account_id = Some("acct-synthetic".into());
                cfg.persist_cookie_jar = false;
                let cookies = tempfile::tempdir().expect("cookie scratch");
                Arc::new(OpenAiResponsesProvider::new_with_cookie_path_for_tests(
                    cfg,
                    cookies.path().join("cookies.json"),
                ))
            }
            Self::Invoke => bedrock(BedrockApiShape::Invoke, self, id, base).await,
            Self::Converse => bedrock(BedrockApiShape::Converse, self, id, base).await,
        }
    }

    /// A plain text answer in this target's format.
    fn reply(self, stream: bool) -> ResponseTemplate {
        let message = json!({
            "id": "msg_1", "type": "message", "role": "assistant", "model": "m",
            "content": [{"type": "text", "text": "ok"}],
            "stop_reason": "end_turn", "stop_sequence": null,
            "usage": {"input_tokens": 3, "output_tokens": 1}});
        match self {
            Self::Compat if stream => sse(&[
                json!({"id": "c1", "object": "chat.completion.chunk", "created": 1, "model": "m",
                       "choices": [{"index": 0, "finish_reason": "stop",
                                    "delta": {"role": "assistant", "content": "ok"}}]}),
            ]),
            Self::Compat => ResponseTemplate::new(200).set_body_json(json!({
                "id": "c1", "object": "chat.completion", "created": 1, "model": "m",
                "choices": [{"index": 0, "finish_reason": "stop",
                             "message": {"role": "assistant", "content": "ok"}}],
                "usage": {"prompt_tokens": 3, "completion_tokens": 1, "total_tokens": 4}})),
            Self::Anthropic | Self::Invoke => ResponseTemplate::new(200).set_body_json(message),
            Self::Converse => ResponseTemplate::new(200).set_body_json(json!({
                "output": {"message": {"role": "assistant", "content": [{"text": "ok"}]}},
                "stopReason": "end_turn",
                "usage": {"inputTokens": 3, "outputTokens": 1, "totalTokens": 4}})),
            Self::Gemini => ResponseTemplate::new(200).set_body_json(json!({
                "candidates": [{"index": 0, "finishReason": "STOP",
                                "content": {"role": "model", "parts": [{"text": "ok"}]}}],
                "usageMetadata": {"promptTokenCount": 3, "candidatesTokenCount": 1,
                                  "totalTokenCount": 4}})),
            Self::Responses(_) => sse(&[json!({"type": "response.completed", "response": {
                "id": "resp_1", "object": "response", "created_at": 1, "status": "completed",
                "model": "m",
                "output": [{"type": "message", "id": "m1", "role": "assistant",
                            "status": "completed", "content": [
                                {"type": "output_text", "text": "ok", "annotations": []}]}],
                "usage": {"input_tokens": 3, "output_tokens": 1, "total_tokens": 4}}})]),
        }
    }
}

async fn bedrock(
    api_shape: BedrockApiShape,
    target: Target,
    id: &str,
    base: &str,
) -> Arc<dyn Provider> {
    let creds = BedrockCreds::BearerKey { key: "k".into() };
    let cfg = BedrockConfig {
        id: id.into(),
        region: REGION.into(),
        model_id: target.upstream().into(),
        api_shape,
        creds: creds.clone(),
        user_agent: None,
        header_extras: Vec::new(),
    };
    let resolved = auth::resolve(&creds, REGION).await.expect("bearer creds");
    Arc::new(
        BedrockProvider::new(cfg, resolved)
            .expect("canonical region")
            .with_runtime_origin_for_tests(base),
    )
}

fn sse(frames: &[Value]) -> ResponseTemplate {
    let mut wire: String = frames
        .iter()
        .map(|f| match f["type"].as_str() {
            Some(event) => format!("event: {event}\ndata: {f}\n\n"),
            None => format!("data: {f}\n\n"),
        })
        .collect();
    wire.push_str("data: [DONE]\n\n");
    ResponseTemplate::new(200).set_body_raw(wire, "text/event-stream")
}

// ---------------------------------------------------------------------------
// The gateway under test
// ---------------------------------------------------------------------------

/// How a chain entry's upstream answers.
#[derive(Clone, Copy, Debug)]
pub(super) enum Answer {
    Serves,
    Fails(u16),
    /// With what the function builds for the target, whole or streamed.
    Sends(fn(Target, bool) -> ResponseTemplate),
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Client {
    Anthropic,
    /// A Messages client asking for a token count.
    AnthropicCount,
    Chat,
    Responses,
}

pub(super) struct Reply {
    pub(super) status: StatusCode,
    pub(super) body: String,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or_else(|e| panic!("{e}: {}", self.body))
    }
}

/// A gateway whose alias `a` walks one stubbed upstream per chain entry.
pub(super) struct Gateway {
    router: Arc<arc_swap::ArcSwap<Router>>,
    upstreams: Vec<MockServer>,
}

impl Gateway {
    pub(super) async fn new(chain: &[(Target, Answer)], stream: bool) -> Self {
        // A refused request never waits on IO, so a long table would spend the
        // task's cooperative budget, and a stub's drop then blocks forever.
        tokio::task::yield_now().await;
        let mut text = format!("version = {CURRENT_CONFIG_VERSION}\n\n");
        let mut names = Vec::new();
        let mut upstreams = Vec::new();
        let mut models = BTreeMap::new();
        for (i, (target, answer)) in chain.iter().enumerate() {
            let template = match answer {
                Answer::Serves => target.reply(stream),
                Answer::Sends(reply) => reply(*target, stream),
                Answer::Fails(status) => ResponseTemplate::new(*status).set_body_json(json!({
                    "error": {"message": "the first target's own words",
                              "type": "invalid_request_error"}})),
            };
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .respond_with(template)
                .mount(&server)
                .await;
            text.push_str(&format!(
                "[providers.p{i}]\n{}\n[models.m{i}]\nprovider = \"p{i}\"\nupstream = \"{}\"\n\n",
                target.provider_toml(&server.uri()),
                target.upstream()
            ));
            names.push(format!("\"m{i}\""));
            let provider = target.provider(&format!("test:p{i}"), &server.uri()).await;
            let model = ResolvedModel::new(
                format!("m{i}"),
                format!("p{i}"),
                provider,
                target.upstream(),
            );
            models.insert(format!("m{i}"), Arc::new(model));
            upstreams.push(server);
        }
        text.push_str(&format!(
            "[aliases]\na = [{}]\n\n[retry]\nmax_attempts = 1\n",
            names.join(", ")
        ));
        let config = parse_config(&text).expect("valid test config");
        let mut router = Router::new(Arc::new(config));
        router.install_resolved_models(models);
        Self {
            router: Arc::new(arc_swap::ArcSwap::from_pointee(router)),
            upstreams,
        }
    }

    pub(super) async fn send(&self, client: Client, body: &Value) -> Reply {
        let state = AppState::for_test(Arc::clone(&self.router));
        let mut headers = HeaderMap::new();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        headers.insert("anthropic-version", HeaderValue::from_static("2023-06-01"));
        let bytes = Ok(Bytes::from(serde_json::to_vec(body).expect("request json")));
        let resp = Box::pin(async {
            match client {
                Client::Anthropic => {
                    ingress_handle(state, headers, None, bytes, AnthropicIngress).await
                }
                Client::AnthropicCount => count_tokens(State(state), headers, None, bytes).await,
                Client::Chat => ingress_handle(state, headers, None, bytes, OpenAiIngress).await,
                Client::Responses => {
                    ingress_handle(state, headers, None, bytes, ResponsesIngress).await
                }
            }
        })
        .await;
        let status = resp.status();
        let body = to_bytes(resp.into_body(), usize::MAX).await.expect("reply");
        Reply {
            status,
            body: String::from_utf8_lossy(&body).into_owned(),
        }
    }

    /// The JSON bodies each upstream received, in chain order.
    pub(super) async fn received(&self) -> Vec<Vec<Value>> {
        let mut all = Vec::new();
        for server in &self.upstreams {
            let requests = server.received_requests().await.expect("recording is on");
            all.push(
                requests
                    .iter()
                    .map(|r| serde_json::from_slice(&r.body).expect("a JSON body"))
                    .collect(),
            );
        }
        all
    }

    /// The body of the one request the first upstream received, as sent.
    pub(super) async fn received_text(&self) -> String {
        let requests = self.upstreams[0].received_requests().await;
        let requests = requests.expect("recording is on");
        assert_eq!(requests.len(), 1);
        String::from_utf8(requests[0].body.clone()).expect("a UTF-8 body")
    }

    async fn contacts(&self) -> Vec<usize> {
        self.received().await.iter().map(Vec::len).collect()
    }

    /// `(lane, reason, count)` of every request refused before dialing.
    fn refusals(&self) -> Vec<(&'static str, &'static str, u64)> {
        self.router
            .load()
            .wire_check_snapshot()
            .local_refusals
            .iter()
            .map(|c| (c.lane.label(), c.reason.as_str(), c.reading.count))
            .collect()
    }
}

// ---------------------------------------------------------------------------
// Requests
// ---------------------------------------------------------------------------

fn freeform_call() -> Value {
    json!({"id": "call_1", "type": "custom",
           "custom": {"name": "run_query", "input": "select caf\u{e9}"}})
}

fn function_call() -> Value {
    json!({"id": "call_2", "type": "function",
           "function": {"name": "lookup", "arguments": "{\"q\":1}"}})
}

fn result(id: &str) -> Value {
    json!({"role": "tool", "tool_call_id": id, "content": "3 rows"})
}

/// A conversation whose second turn made `calls`, each answered, and that
/// went on for another turn.
fn history(calls: &[Value]) -> Value {
    let mut messages = vec![
        json!({"role": "user", "content": "go"}),
        json!({"role": "assistant", "content": null, "tool_calls": calls}),
    ];
    messages.extend(
        calls
            .iter()
            .map(|c| result(c["id"].as_str().expect("an id"))),
    );
    messages.push(json!({"role": "user", "content": "next"}));
    json!({"model": "a", "max_tokens": 64, "messages": messages})
}

/// `body` whose second turn also holds a refusal, as a content part.
fn with_refusal_part(mut body: Value) -> Value {
    body["messages"][1]["content"] = json!([{"type": "refusal", "refusal": "no"}]);
    body
}

/// `body` whose second turn also holds a refusal, as the message's member.
fn with_refusal_member(mut body: Value) -> Value {
    body["messages"][1]["refusal"] = json!("no");
    body
}

fn plain() -> Value {
    json!({"model": "a", "max_tokens": 64, "messages": [{"role": "user", "content": "hi"}]})
}

/// `body` declaring a function tool and the freeform tool its history calls.
fn declaring_tools(mut body: Value) -> Value {
    body["tools"] = json!([
        {"type": "function", "function": {"name": "lookup", "parameters": {
            "type": "object", "properties": {"q": {"type": "integer"}}}}},
        {"type": "custom", "custom": {"name": "run_query", "format": {"type": "text"}}}
    ]);
    body
}

/// The requests that hold a past freeform call, some without its body, each
/// whole and streamed.
fn freeform_requests() -> Vec<(String, bool, Value)> {
    let alone = history(&[freeform_call()]);
    let mixed = history(&[function_call(), freeform_call()]);
    let mut refused = alone.clone();
    refused["messages"][1]["refusal"] = json!("I will not say why.");
    let mut refused_after_text = refused.clone();
    refused_after_text["messages"][1]["content"] = json!("Let me look.");
    let mut requests = Vec::new();
    for (name, body) in [
        ("beside a refusal", refused),
        ("beside text and a refusal", refused_after_text),
        ("undeclared", alone.clone()),
        ("beside a refusal part", with_refusal_part(alone.clone())),
        (
            "beside a refusal member",
            with_refusal_member(alone.clone()),
        ),
        ("declared", declaring_tools(alone)),
        ("undeclared beside a function call", mixed.clone()),
        ("declared beside a function call", declaring_tools(mixed)),
        (
            "typed custom without a body",
            history(&[json!({"id": "call_1", "type": "custom"})]),
        ),
        (
            "typed custom with a null body",
            history(&[json!({"id": "call_1", "type": "custom", "custom": null})]),
        ),
        (
            "a body beside an empty function",
            history(&[json!({"id": "call_1", "type": "function", "function": {},
                             "custom": {"name": "run_query", "input": "x"}})]),
        ),
    ] {
        for stream in [false, true] {
            let mut body = body.clone();
            body["stream"] = json!(stream);
            requests.push((format!("{name}, stream={stream}"), stream, body));
        }
    }
    requests
}

fn refusal_body() -> Value {
    json!({"error": {"message": DETAIL, "type": "invalid_request_error",
                     "param": null, "code": "invalid_request_error"}})
}

// ---------------------------------------------------------------------------
// Direct routing
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_target_of_another_format_refuses_a_past_freeform_call_before_dialing() {
    for target in NOT_CHAT {
        for (name, stream, body) in freeform_requests() {
            let gateway = Gateway::new(&[(target, Answer::Serves)], stream).await;

            let reply = gateway.send(Client::Chat, &body).await;

            let row = format!("{target:?}, {name}");
            assert_eq!(gateway.received().await, [[] as [Value; 0]], "{row}");
            assert_eq!(
                reply.status,
                StatusCode::BAD_REQUEST,
                "{row}: {}",
                reply.body
            );
            assert_eq!(reply.json(), refusal_body(), "{row}");
            assert_eq!(
                gateway.refusals(),
                [(target.lane(), "unrepresentable", 1)],
                "{row}"
            );
            let learned = gateway.router.load().learned_capability_snapshot();
            assert!(learned.is_empty(), "{row}: {learned:?}");
        }
    }
}

#[tokio::test]
async fn a_chat_target_receives_a_past_freeform_call_and_its_result_as_written() {
    for (name, stream, body) in freeform_requests() {
        let gateway = Gateway::new(&[(Target::Compat, Answer::Serves)], stream).await;

        let reply = gateway.send(Client::Chat, &body).await;

        assert_eq!(reply.status, StatusCode::OK, "{name}: {}", reply.body);
        let received = gateway.received().await;
        assert_eq!(received[0].len(), 1, "{name}");
        assert_eq!(received[0][0]["messages"], body["messages"], "{name}");
    }
}

/// A Messages client whose assistant turn carries the Chat field gets the
/// refusal in its own envelope.
#[tokio::test]
async fn a_messages_client_gets_the_refusal_in_its_own_envelope() {
    let body = history(&[freeform_call()]);
    let gateway = Gateway::new(&[(Target::Anthropic, Answer::Serves)], false).await;

    let reply = gateway.send(Client::Anthropic, &body).await;

    assert_eq!(gateway.contacts().await, [0], "{}", reply.body);
    assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{}", reply.body);
    assert_eq!(
        reply.json(),
        json!({"type": "error",
               "error": {"type": "invalid_request_error", "message": DETAIL}})
    );
}

#[tokio::test]
async fn a_token_count_refuses_a_past_freeform_call_before_dialing() {
    for target in [Target::Anthropic, Target::Invoke, Target::Converse] {
        let kept: fn(Value) -> Value = |body| body;
        for (row, dressed) in [
            ("alone", kept),
            ("beside a refusal part", with_refusal_part),
            ("beside a refusal member", with_refusal_member),
        ] {
            let gateway = Gateway::new(&[(target, Answer::Serves)], false).await;
            let refused = dressed(history(&[freeform_call()]));

            let reply = gateway.send(Client::AnthropicCount, &refused).await;

            let row = format!("{target:?}, {row}");
            assert_eq!(gateway.contacts().await, [0], "{row}: {}", reply.body);
            assert_eq!(
                reply.status,
                StatusCode::BAD_REQUEST,
                "{row}: {}",
                reply.body
            );
            assert_eq!(
                reply.json(),
                json!({"type": "error",
                       "error": {"type": "invalid_request_error", "message": DETAIL}}),
                "{row}"
            );

            let control = dressed(history(&[function_call()]));
            gateway.send(Client::AnthropicCount, &control).await;
            assert_eq!(gateway.contacts().await, [1], "control, {row}");
        }
    }
}

/// The history also holds plain-text reasoning, which every one of these
/// formats drops and counts when the request is sent.
#[tokio::test]
async fn a_refused_request_counts_toward_its_lane_but_leaves_no_drop() {
    let kept: fn(Value) -> Value = |body| body;
    for target in NOT_CHAT {
        let provider = target.provider("test:p", "http://127.0.0.1:9").await;
        for (row, provenance, dressed) in [
            ("alone", RequestProvenance::OpenaiIngress, kept),
            (
                "beside a refusal member",
                RequestProvenance::OpenaiIngress,
                with_refusal_member,
            ),
            (
                "beside a refusal part",
                RequestProvenance::OpenaiIngress,
                with_refusal_part,
            ),
            (
                "beside a Responses client's refusal part",
                RequestProvenance::ResponsesIngress,
                with_refusal_part,
            ),
        ] {
            let row = format!("{target:?}, {row}");
            let build = |call: Value| {
                let mut body = dressed(history(&[call]));
                body["messages"][1]["reasoning"] = json!("thinking aloud");
                let mut req: ChatRequest =
                    serde_json::from_value(body).expect("a canonical request");
                req.routectl_internal.provenance = provenance;
                let slot = RequestObservation::new();
                req.routectl_internal.observation = Some(slot.clone());
                (provider.normalize_request(&req), slot)
            };

            let (refused, refused_slot) = build(freeform_call());
            let (sent, sent_slot) = build(function_call());

            let err = refused.expect_err("refused");
            assert_eq!(
                err.refusal_reason(),
                Some(RefusalReason::Unrepresentable),
                "{row}"
            );
            assert_eq!(refused_slot.snapshot().translation_drops, 0, "{row}");
            assert!(sent.is_ok(), "control, {row}: {sent:?}");
            assert!(sent_slot.snapshot().translation_drops > 0, "control, {row}");
            assert!(
                !refused_slot.note_lane_seen(target.drop_lane()),
                "{row}: the refused request is in the lane's volume"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Calls that are not freeform
// ---------------------------------------------------------------------------

/// Every object typed `key` or held under a `key` member of `value`.
fn objects(value: &Value, key: &str, out: &mut Vec<Value>) {
    match value {
        Value::Array(items) => items.iter().for_each(|v| objects(v, key, out)),
        Value::Object(map) => {
            if map.get("type").and_then(Value::as_str) == Some(key) {
                out.push(value.clone());
            }
            for (name, member) in map {
                if name == key {
                    out.push(member.clone());
                } else {
                    objects(member, key, out);
                }
            }
        }
        _ => {}
    }
}

/// A past call that is not freeform, and what each format is sent for it:
/// its name, then its arguments in the Anthropic, Converse, Gemini and
/// Responses shapes. Gemini is sent no call when it has no arguments here.
struct Kept {
    row: &'static str,
    call: Value,
    name: &'static str,
    anthropic: Value,
    converse: Value,
    gemini: Option<Value>,
    responses: &'static str,
}

fn kept_calls() -> Vec<Kept> {
    let function = |arguments: Value| {
        json!({"id": "call_1", "type": "function",
               "function": {"name": "lookup", "arguments": arguments}})
    };
    let nameless = |row, call| Kept {
        row,
        call,
        name: "",
        anthropic: json!({}),
        converse: json!({}),
        gemini: None,
        responses: "{}",
    };
    vec![
        Kept {
            row: "well-formed arguments",
            call: function(json!("{\"q\":1}")),
            name: "lookup",
            anthropic: json!({"q": 1}),
            converse: json!({"q": 1}),
            gemini: Some(json!({"q": 1})),
            responses: "{\"q\":1}",
        },
        Kept {
            row: "arguments that are not JSON",
            call: function(json!("not json")),
            name: "lookup",
            anthropic: json!({"_arguments": "not json"}),
            converse: json!({"_arguments": "not json"}),
            gemini: Some(json!({})),
            responses: "not json",
        },
        Kept {
            row: "empty arguments",
            call: function(json!("")),
            name: "lookup",
            anthropic: json!({}),
            converse: json!({}),
            gemini: Some(json!({})),
            responses: "{}",
        },
        Kept {
            row: "arguments sent as an object",
            call: function(json!({"q": 1})),
            name: "lookup",
            anthropic: json!({}),
            converse: json!({"q": 1}),
            gemini: Some(json!({})),
            responses: "{\"q\":1}",
        },
        Kept {
            row: "a function call with a stray custom member",
            call: json!({"id": "call_1", "type": "function", "custom": {"note": "x"},
                         "function": {"name": "lookup", "arguments": "{\"q\":1}"}}),
            name: "lookup",
            anthropic: json!({"q": 1}),
            converse: json!({"q": 1}),
            gemini: Some(json!({"q": 1})),
            responses: "{\"q\":1}",
        },
        nameless(
            "a function call without its function",
            json!({"id": "call_1", "type": "function"}),
        ),
        Kept {
            row: "a call typed custom that carries only a function",
            call: json!({"id": "call_1", "type": "custom", "custom": null,
                         "function": {"name": "lookup", "arguments": "{\"q\":1}"}}),
            name: "lookup",
            anthropic: json!({"q": 1}),
            converse: json!({"q": 1}),
            gemini: Some(json!({"q": 1})),
            responses: "{\"q\":1}",
        },
    ]
}

impl Kept {
    fn expected(&self, target: Target) -> Vec<Value> {
        match target {
            Target::Anthropic | Target::Invoke => vec![json!({
                "type": "tool_use", "id": "call_1", "name": self.name, "input": self.anthropic})],
            Target::Converse => vec![json!({
                "toolUseId": "call_1", "name": self.name, "input": self.converse})],
            Target::Gemini => self
                .gemini
                .iter()
                .map(|args| json!({"name": self.name, "args": args}))
                .collect(),
            Target::Responses(_) => vec![json!({
                "type": "function_call", "call_id": "call_1", "name": self.name,
                "arguments": self.responses})],
            Target::Compat => vec![self.call.clone()],
        }
    }
}

#[tokio::test]
async fn a_past_call_that_is_not_freeform_is_sent_to_every_other_format() {
    for target in NOT_CHAT {
        for kept in kept_calls() {
            let gateway = Gateway::new(&[(target, Answer::Serves)], false).await;

            let reply = gateway
                .send(Client::Chat, &history(std::slice::from_ref(&kept.call)))
                .await;

            let row = format!("{target:?}, {}", kept.row);
            assert_eq!(reply.status, StatusCode::OK, "{row}: {}", reply.body);
            let received = gateway.received().await;
            assert_eq!(received[0].len(), 1, "{row}");
            let key = match target {
                Target::Converse => "toolUse",
                Target::Gemini => "functionCall",
                Target::Responses(_) => "function_call",
                _ => "tool_use",
            };
            let mut calls = Vec::new();
            objects(&received[0][0], key, &mut calls);
            assert_eq!(calls, kept.expected(target), "{row}");
            if target == Target::Gemini {
                let mut results = Vec::new();
                objects(&received[0][0], "functionResponse", &mut results);
                assert_eq!(results.len(), 1, "{row}");
                assert_eq!(results[0]["name"], kept.name, "{row}");
            }
        }
    }
}

/// A Responses client's freeform call is an item of its own, which no target
/// refuses, with or without a refusal in the turn before it. A Responses
/// upstream that takes the call gets it after the refusal.
#[tokio::test]
async fn a_refusal_beside_a_responses_clients_freeform_call_is_served_before_it() {
    let call = json!({"type": "custom_tool_call", "call_id": "call_1", "name": "run_query",
                      "input": "x"});
    let user = |text: &str| {
        json!({"type": "message", "role": "user",
               "content": [{"type": "input_text", "text": text}]})
    };
    let said = |part: Value| json!({"type": "message", "role": "assistant", "content": [part]});
    let refusal = said(json!({"type": "refusal", "refusal": "no"}));
    let as_text = said(json!({"type": "output_text", "text": "no"}));
    for target in NOT_CHAT.into_iter().chain([Target::Compat]) {
        for refused in [false, true] {
            // Arrange
            let gateway = Gateway::new(&[(target, Answer::Serves)], false).await;
            let mut input = vec![user("go")];
            input.extend(refused.then(|| refusal.clone()));
            input.extend([
                call.clone(),
                json!({"type": "custom_tool_call_output", "call_id": "call_1", "output": "y"}),
                user("next"),
            ]);

            // Act
            let body = json!({"model": "a", "input": input});
            let reply = gateway.send(Client::Responses, &body).await;

            // Assert
            let row = format!("{target:?}, refused={refused}");
            assert_eq!(reply.status, StatusCode::OK, "{row}: {}", reply.body);
            assert_eq!(gateway.refusals(), [], "{row}");
            let received = gateway.received().await;
            assert_eq!(received[0].len(), 1, "{row}");
            let want = match target {
                Target::Responses(AuthKind::BedrockMantle) => {
                    let mut kept = vec![user("go")];
                    kept.extend(refused.then(|| as_text.clone()));
                    kept.push(user("next"));
                    kept
                }
                Target::Responses(_) => input,
                _ => continue,
            };
            assert_eq!(received[0][0]["input"], json!(want), "{row}");
        }
    }
}

/// openai-compat takes a freeform call: a Responses client's refusal is the
/// text of the turn that makes it.
#[tokio::test]
async fn a_chat_body_holds_the_refusal_text_beside_a_freeform_call() {
    let provider = Target::Compat
        .provider("test:p", "http://127.0.0.1:9")
        .await;
    for (row, body, content) in [
        ("control", history(&[freeform_call()]), Value::Null),
        (
            "refusal part",
            with_refusal_part(history(&[freeform_call()])),
            json!([{"type": "text", "text": "no"}]),
        ),
    ] {
        let mut req: ChatRequest = serde_json::from_value(body).expect("a canonical request");
        req.routectl_internal.provenance = RequestProvenance::ResponsesIngress;

        let sent = provider.normalize_request(&req).expect("sent");

        assert_eq!(
            sent["messages"][1],
            json!({"role": "assistant", "content": content, "tool_calls": [freeform_call()]}),
            "{row}"
        );
    }
}

/// A Responses client's own freeform items ride to a Responses upstream as
/// written; Mantle, which takes only reviewed item kinds, still leaves them
/// out and serves the request.
#[tokio::test]
async fn a_responses_clients_freeform_items_are_never_refused_on_a_responses_target() {
    let items = [
        json!({"type": "custom_tool_call", "call_id": "call_1", "name": "run_query",
               "input": "select caf\u{e9}"}),
        json!({"type": "custom_tool_call_output", "call_id": "call_1", "output": "3 rows"}),
    ];
    let message = |text: &str| {
        json!({"type": "message", "role": "user",
               "content": [{"type": "input_text", "text": text}]})
    };
    let body = json!({"model": "a", "input": [
        message("go"), items[0].clone(), items[1].clone(), message("next")]});
    for (auth_kind, carried) in [
        (AuthKind::ApiKey, true),
        (AuthKind::ChatgptOauth, true),
        (AuthKind::BedrockMantle, false),
    ] {
        let gateway = Gateway::new(&[(Target::Responses(auth_kind), Answer::Serves)], false).await;

        let reply = gateway.send(Client::Responses, &body).await;

        assert_eq!(
            reply.status,
            StatusCode::OK,
            "{auth_kind:?}: {}",
            reply.body
        );
        let received = gateway.received().await;
        let sent: Vec<Value> = received[0][0]["input"]
            .as_array()
            .expect("input items")
            .iter()
            .filter(|i| i["type"] != "message")
            .cloned()
            .collect();
        let expected: &[Value] = if carried { &items } else { &[] };
        assert_eq!(sent, expected, "{auth_kind:?}");
    }
}

// ---------------------------------------------------------------------------
// Fallback chains
// ---------------------------------------------------------------------------

/// One walk: what the client gets, and how often each upstream was dialed.
struct Walk {
    name: &'static str,
    chain: Vec<(Target, Answer)>,
    status: StatusCode,
    /// Text the client's body holds.
    says: &'static str,
    contacts: Vec<usize>,
}

fn walks(refusing: Target) -> Vec<Walk> {
    let refuses = (refusing, Answer::Serves);
    let serves = (Target::Compat, Answer::Serves);
    let fails = |status| (Target::Compat, Answer::Fails(status));
    vec![
        Walk {
            name: "refusal, then a Chat target",
            chain: vec![refuses, serves],
            status: StatusCode::OK,
            says: "ok",
            contacts: vec![0, 1],
        },
        Walk {
            name: "Chat 503, refusal, then a Chat target",
            chain: vec![fails(503), refuses, serves],
            status: StatusCode::OK,
            says: "ok",
            contacts: vec![1, 0, 1],
        },
        Walk {
            name: "Chat 400, then refusal",
            chain: vec![fails(400), refuses],
            status: StatusCode::BAD_REQUEST,
            says: "the first target's own words",
            contacts: vec![1, 0],
        },
        // A refusal raised before dialing never replaces the error of a
        // target that was dialed.
        Walk {
            name: "Chat 503, then refusal",
            chain: vec![fails(503), refuses],
            status: StatusCode::SERVICE_UNAVAILABLE,
            says: "the first target's own words",
            contacts: vec![1, 0],
        },
        Walk {
            name: "refusal, then Chat 503",
            chain: vec![refuses, fails(503)],
            status: StatusCode::SERVICE_UNAVAILABLE,
            says: "HTTP 503",
            contacts: vec![0, 1],
        },
    ]
}

#[tokio::test]
async fn a_walk_passes_a_refusing_target_without_dialing_it() {
    for refusing in NOT_CHAT {
        for (declared, stream) in [(false, false), (false, true), (true, false), (true, true)] {
            for walk in walks(refusing) {
                let gateway = Gateway::new(&walk.chain, stream).await;
                let mut body = history(&[freeform_call()]);
                if declared {
                    body = declaring_tools(body);
                }
                body["stream"] = json!(stream);

                let reply = gateway.send(Client::Chat, &body).await;

                let row = format!(
                    "{refusing:?}, {}, declared={declared}, stream={stream}",
                    walk.name
                );
                assert_eq!(gateway.contacts().await, walk.contacts, "{row}");
                assert_eq!(reply.status, walk.status, "{row}: {}", reply.body);
                assert!(reply.body.contains(walk.says), "{row}: {}", reply.body);
                assert_eq!(
                    gateway.refusals(),
                    [(refusing.lane(), "unrepresentable", 1)],
                    "{row}"
                );
                for (sent, (target, _)) in gateway.received().await.iter().zip(&walk.chain) {
                    if let (Target::Compat, [sent]) = (target, sent.as_slice()) {
                        assert_eq!(sent["messages"], body["messages"], "{row}");
                        assert_eq!(sent.get("tools"), body.get("tools"), "{row}");
                    }
                }
            }
        }
    }
}

/// Each breaker opens on one failure, so a target still dialed after it
/// refused was not charged. The outage row shows an open breaker is seen.
#[tokio::test]
async fn a_refusal_leaves_the_refusing_targets_breaker_closed() {
    let first_request = history(&[freeform_call()]);
    for refusing in NOT_CHAT {
        let chain = [(refusing, Answer::Serves), (Target::Compat, Answer::Serves)];
        let gateway = Gateway::new(&chain, false).await;

        gateway.send(Client::Chat, &first_request).await;
        let reply = gateway.send(Client::Chat, &plain()).await;

        assert_eq!(reply.status, StatusCode::OK, "{refusing:?}: {}", reply.body);
        assert_eq!(gateway.contacts().await, [1, 1], "{refusing:?}");
    }

    let outage = [
        (Target::Compat, Answer::Fails(503)),
        (Target::Compat, Answer::Serves),
    ];
    let gateway = Gateway::new(&outage, false).await;
    gateway.send(Client::Chat, &first_request).await;
    gateway.send(Client::Chat, &plain()).await;
    assert_eq!(gateway.contacts().await, [1, 2], "control: an open breaker");
}

/// Every format but Chat refuses the freeform call, and all but Responses
/// the image as well; the walk still ends at the Chat target, which takes
/// both as written.
#[tokio::test]
async fn a_walk_reaches_the_chat_target_with_a_freeform_call_and_an_image_by_file_id() {
    for stream in [false, true] {
        // Arrange
        let mut body = history(&[freeform_call()]);
        body["stream"] = json!(stream);
        body["messages"][3]["content"] = json!([
            {"type": "text", "text": "look"},
            {"type": "image_url", "image_url": {"file_id": "file-synthetic-1", "detail": "low"}}
        ]);
        let chain: Vec<_> = NOT_CHAT[..5]
            .iter()
            .chain([&Target::Compat])
            .map(|target| (*target, Answer::Serves))
            .collect();
        let gateway = Gateway::new(&chain, stream).await;

        // Act
        let reply = gateway.send(Client::Chat, &body).await;

        // Assert
        assert_eq!(
            reply.status,
            StatusCode::OK,
            "stream={stream}: {}",
            reply.body
        );
        let received = gateway.received().await;
        let dialed: Vec<usize> = received.iter().map(Vec::len).collect();
        assert_eq!(dialed, [0, 0, 0, 0, 0, 1], "stream={stream}");
        assert_eq!(
            received[5][0]["messages"], body["messages"],
            "stream={stream}"
        );
        let mut refused = gateway.refusals();
        refused.sort_unstable();
        let mut want: Vec<_> = NOT_CHAT[..5]
            .iter()
            .map(|target| (target.lane(), "unrepresentable", 1))
            .collect();
        want.sort_unstable();
        assert_eq!(refused, want, "stream={stream}");
    }
}
