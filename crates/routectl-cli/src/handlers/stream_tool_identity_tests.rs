//! A streamed tool call as an OpenAI-dialect client assembles it. Each case
//! drives the real Chat Completions handler against a real egress and a mock
//! upstream, then folds the served `delta.tool_calls` with the openai-python
//! SDK's merge rule (`openai/lib/streaming/_deltas.py` `accumulate_delta`):
//! a string field present on a later delta is APPENDED to the snapshot,
//! except `index` and `type`, which are replaced. So a call's id and name
//! survive intact only when no later delta repeats them.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::body::{Bytes, to_bytes};
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use routectl_providers::bedrock::{
    BedrockApiShape, BedrockConfig, BedrockCreds, BedrockProvider, auth,
};
use routectl_router::{
    AliasValue, CURRENT_CONFIG_VERSION, Config, ModelEntry, ProviderEntry, ResolvedModel,
    RetryPolicy, Router, parse_config,
};
use serde_json::{Map, Value, json};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::handlers::chat_completions::chat_completions;
use crate::server::AppState;

pub(super) const ALIAS: &str = "a";
pub(super) const NICKNAME: &str = "m";
pub(super) const PROVIDER: &str = "p";
pub(super) const UPSTREAM_MODEL: &str = "upstream";
pub(super) const TOOL_NAME: &str = "get_weather";
pub(super) const FRAGMENTS: [&str; 2] = ["{\"city\":", "\"Paris\"}"];
pub(super) const FULL_ARGUMENTS: &str = "{\"city\":\"Paris\"}";
pub(super) const EMPTY_ARGUMENTS: &str = "{}";

// ---------------------------------------------------------------------------
// Client-side fold
// ---------------------------------------------------------------------------

fn has_indexed_entries(value: &Value) -> bool {
    value
        .as_array()
        .is_some_and(|items| items.iter().any(|e| e.get("index").is_some()))
}

/// openai-python `accumulate_delta`, line for line over JSON values.
fn accumulate_delta(acc: &mut Map<String, Value>, delta: &Map<String, Value>) {
    for (key, delta_value) in delta {
        let absent = acc.get(key).is_none_or(Value::is_null);
        if absent {
            if has_indexed_entries(delta_value) {
                acc.insert(key.clone(), Value::Array(Vec::new()));
            } else {
                acc.insert(key.clone(), delta_value.clone());
                continue;
            }
        }
        if key == "index" || key == "type" {
            acc.insert(key.clone(), delta_value.clone());
            continue;
        }
        let slot = acc.get_mut(key).expect("present after the absent branch");
        merge_value(slot, delta_value);
    }
}

fn merge_value(slot: &mut Value, delta_value: &Value) {
    match (slot, delta_value) {
        (Value::String(acc), Value::String(more)) => acc.push_str(more),
        (Value::Number(acc), Value::Number(more)) => {
            let sum = acc.as_f64().unwrap_or(0.0) + more.as_f64().unwrap_or(0.0);
            *acc = serde_json::Number::from_f64(sum).expect("finite sum");
        }
        (Value::Object(acc), Value::Object(more)) => accumulate_delta(acc, more),
        (Value::Array(acc), Value::Array(more)) => merge_indexed_list(acc, more),
        (slot, other) => panic!("SDK raises on a type change: {slot} then {other}"),
    }
}

fn merge_indexed_list(acc: &mut Vec<Value>, more: &[Value]) {
    let scalars = acc.iter().all(|x| x.is_string() || x.is_number());
    if scalars && (!acc.is_empty() || !has_indexed_entries(&Value::Array(more.to_vec()))) {
        acc.extend(more.iter().cloned());
        return;
    }
    for entry in more {
        let index = entry["index"].as_u64().expect("indexed entry") as usize;
        if index < acc.len() {
            let target = acc[index]
                .as_object_mut()
                .expect("indexed entry is an object");
            accumulate_delta(target, entry.as_object().expect("object entry"));
        } else {
            acc.push(entry.clone());
        }
    }
}

/// What the client holds for one tool call once the stream ends.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct AssembledCall {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) arguments: String,
}

/// The served stream as the client sees it: every `delta.tool_calls` entry
/// in order with its choice index, and each choice's message as the SDK fold
/// assembles it.
pub(super) struct Served {
    pub(super) wire: Vec<(u64, Value)>,
    messages: BTreeMap<u64, Map<String, Value>>,
}

impl Served {
    /// The call the client assembled at `(choice, index)`.
    pub(super) fn call(&self, choice: u64, index: usize) -> AssembledCall {
        let call = self
            .messages
            .get(&choice)
            .and_then(|m| m.get("tool_calls"))
            .and_then(|calls| calls.get(index))
            .cloned()
            .unwrap_or(Value::Null);
        let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
        AssembledCall {
            id: text(&call["id"]),
            name: text(&call["function"]["name"]),
            arguments: text(&call["function"]["arguments"]),
        }
    }

    pub(super) fn wire_json(&self) -> Value {
        Value::Array(
            self.wire
                .iter()
                .map(|(choice, call)| json!({"choice": choice, "call": call}))
                .collect(),
        )
    }
}

pub(super) fn fold_served_sse(body: &str) -> Served {
    let mut messages: BTreeMap<u64, Map<String, Value>> = BTreeMap::new();
    let mut wire = Vec::new();
    for data in body
        .split("\n\n")
        .filter_map(|frame| frame.lines().find_map(|l| l.strip_prefix("data: ")))
        .filter(|data| *data != "[DONE]")
    {
        let chunk: Value = serde_json::from_str(data).expect("served chunk is JSON");
        for choice in chunk["choices"].as_array().into_iter().flatten() {
            let Some(delta) = choice["delta"].as_object() else {
                continue;
            };
            let index = choice["index"].as_u64().expect("choice index");
            if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
                wire.extend(calls.iter().map(|c| (index, c.clone())));
            }
            accumulate_delta(messages.entry(index).or_default(), delta);
        }
    }
    Served { wire, messages }
}

/// Assert each identity field reaches the wire on exactly one delta per
/// `(choice, index)` slot.
pub(super) fn assert_identity_once_per_slot(served: &Served) {
    let mut sightings: BTreeMap<(u64, u64, &str), usize> = BTreeMap::new();
    for (choice, call) in &served.wire {
        let index = call["index"].as_u64().expect("tool call index");
        let fields = [
            ("id", &call["id"]),
            ("type", &call["type"]),
            ("name", &call["function"]["name"]),
        ];
        for (field, value) in fields {
            if value.is_string() {
                *sightings.entry((*choice, index, field)).or_default() += 1;
            }
        }
    }
    for ((choice, index, field), count) in sightings {
        assert_eq!(
            count,
            1,
            "{field} of slot ({choice}, {index}) sent {count} times; wire: {}",
            served.wire_json()
        );
    }
}

/// Assert the client assembled exactly one `id`, one `name` and the
/// complete arguments for the first call, and the wire named each once.
pub(super) fn assert_assembled(served: &Served, id: &str, arguments: &str) {
    let expected = AssembledCall {
        id: id.to_string(),
        name: TOOL_NAME.to_string(),
        arguments: arguments.to_string(),
    };
    assert_eq!(
        served.call(0, 0),
        expected,
        "served delta.tool_calls: {}",
        served.wire_json()
    );
    assert_identity_once_per_slot(served);
}

#[test]
fn sdk_fold_appends_repeated_strings_and_replaces_type() {
    // Arrange: two deltas for one index that both carry id, type and name.
    let first = json!({"tool_calls": [{"index": 0, "id": "c", "type": "function",
        "function": {"name": "f", "arguments": "{"}}]});
    let second = json!({"tool_calls": [{"index": 0, "id": "c", "type": "function",
        "function": {"name": "f", "arguments": "}"}}]});
    let mut message = Map::new();

    // Act
    accumulate_delta(&mut message, first.as_object().unwrap());
    accumulate_delta(&mut message, second.as_object().unwrap());

    // Assert
    let call = &message["tool_calls"][0];
    assert_eq!(call["id"], "cc");
    assert_eq!(call["type"], "function");
    assert_eq!(call["function"]["name"], "ff");
    assert_eq!(call["function"]["arguments"], "{}");
}

// ---------------------------------------------------------------------------
// Serving one streamed request through the Chat Completions handler
// ---------------------------------------------------------------------------

pub(super) fn chat_request() -> Bytes {
    let body = json!({
        "model": ALIAS,
        "stream": true,
        "messages": [{"role": "user", "content": "weather in Paris?"}],
        "tools": [{"type": "function", "function": {
            "name": TOOL_NAME,
            "parameters": {"type": "object", "properties": {"city": {"type": "string"}}}
        }}]
    });
    Bytes::from(serde_json::to_vec(&body).expect("request serializes"))
}

pub(super) async fn serve_chat_stream(router: Router) -> Served {
    let (status, body) = serve_chat_body(router).await;
    assert!(status.is_success(), "{status}: {body}");
    fold_served_sse(&body)
}

/// The status and raw SSE body one streamed Chat request is served.
pub(super) async fn serve_chat_body(router: Router) -> (StatusCode, String) {
    let swap = Arc::new(arc_swap::ArcSwap::from_pointee(router));
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    let resp = chat_completions(
        State(AppState::for_test(swap)),
        headers,
        None,
        Ok(chat_request()),
    )
    .await;
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), usize::MAX)
        .await
        .expect("client body");
    let body = String::from_utf8(bytes.to_vec()).expect("utf-8 body");
    (status, body)
}

pub(super) async fn mock_upstream(template: ResponseTemplate) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(template)
        .mount(&server)
        .await;
    server
}

pub(super) fn sse_template(body: String) -> ResponseTemplate {
    ResponseTemplate::new(200)
        .insert_header("content-type", "text/event-stream")
        .set_body_string(body)
}

pub(super) async fn entry_router(provider: ProviderEntry) -> Router {
    let mut retry = RetryPolicy::default();
    retry.max_attempts = 1;
    let config = Config {
        providers: BTreeMap::from([(PROVIDER.to_string(), provider)]),
        models: BTreeMap::from([(
            NICKNAME.to_string(),
            ModelEntry::new(PROVIDER, UPSTREAM_MODEL),
        )]),
        aliases: BTreeMap::from([(ALIAS.to_string(), AliasValue::Single(NICKNAME.to_string()))]),
        retry,
        ..Default::default()
    };
    let secrets: Arc<dyn routectl_auth::SecretStore> = Arc::new(routectl_auth::MemoryStore::new());
    let cookies = tempfile::tempdir().expect("cookie scratch");
    crate::server::build_router_from_config_with_cookie_path_for_tests(
        Arc::new(config),
        secrets,
        cookies.path().join("chatgpt.json"),
        false,
    )
    .await
    .expect("build router")
}

// ---------------------------------------------------------------------------
// anthropic-api lane
// ---------------------------------------------------------------------------

const ANTHROPIC_TOOL_ID: &str = "toolu_01";

fn anthropic_tool_stream(partial_json: &[&str]) -> String {
    let mut events = vec![
        (
            "message_start",
            json!({"type": "message_start", "message": {
            "id": "msg_1", "type": "message", "role": "assistant", "model": UPSTREAM_MODEL,
            "content": [], "stop_reason": null, "stop_sequence": null,
            "usage": {"input_tokens": 3, "output_tokens": 0}}}),
        ),
        (
            "content_block_start",
            json!({"type": "content_block_start", "index": 0,
            "content_block": {"type": "tool_use", "id": ANTHROPIC_TOOL_ID,
                              "name": TOOL_NAME, "input": {}}}),
        ),
    ];
    for fragment in partial_json {
        events.push((
            "content_block_delta",
            json!({"type": "content_block_delta", "index": 0,
            "delta": {"type": "input_json_delta", "partial_json": fragment}}),
        ));
    }
    events.extend([
        (
            "content_block_stop",
            json!({"type": "content_block_stop", "index": 0}),
        ),
        (
            "message_delta",
            json!({"type": "message_delta",
            "delta": {"stop_reason": "tool_use", "stop_sequence": null},
            "usage": {"output_tokens": 5}}),
        ),
        ("message_stop", json!({"type": "message_stop"})),
    ]);
    events
        .iter()
        .map(|(name, data)| format!("event: {name}\ndata: {data}\n\n"))
        .collect()
}

async fn serve_anthropic_lane(partial_json: &[&str]) -> Served {
    let upstream = mock_upstream(sse_template(anthropic_tool_stream(partial_json))).await;
    let provider = ProviderEntry::anthropic_api(crate::test_secret::file_ref("k"))
        .with_base_url(upstream.uri());
    serve_chat_stream(entry_router(provider).await).await
}

#[tokio::test]
async fn anthropic_lane_multi_fragment_call_assembles_one_id_and_name() {
    // Arrange: the empty opening fragment Anthropic sends, then two halves.
    let fragments = ["", FRAGMENTS[0], FRAGMENTS[1]];

    // Act
    let served = serve_anthropic_lane(&fragments).await;

    // Assert
    assert_assembled(&served, ANTHROPIC_TOOL_ID, FULL_ARGUMENTS);
}

#[tokio::test]
async fn anthropic_lane_zero_argument_call_assembles_one_id_and_name() {
    // Arrange: a parameterless call streams one fragment holding the whole
    // empty object.
    let fragments = ["", EMPTY_ARGUMENTS];

    // Act
    let served = serve_anthropic_lane(&fragments).await;

    // Assert
    assert_assembled(&served, ANTHROPIC_TOOL_ID, EMPTY_ARGUMENTS);
}

// ---------------------------------------------------------------------------
// openai-compat lane
// ---------------------------------------------------------------------------

const COMPAT_TOOL_ID: &str = "call_01";

/// A Chat Completions stream whose first tool delta carries `id` (when
/// given), `type` and `name`, and whose later deltas carry arguments only,
/// as OpenAI itself streams a call.
fn compat_tool_stream(id: Option<&str>, fragments: &[&str]) -> String {
    let chunk = |delta: Value, finish: Value| {
        json!({"id": "c1", "object": "chat.completion.chunk",
               "created": 1_700_000_000_i64, "model": UPSTREAM_MODEL,
               "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]})
    };
    let mut opening = json!({"index": 0, "type": "function",
        "function": {"name": TOOL_NAME, "arguments": ""}});
    if let Some(id) = id {
        opening["id"] = json!(id);
    }
    let mut chunks = vec![
        chunk(json!({"role": "assistant", "content": null}), Value::Null),
        chunk(json!({"tool_calls": [opening]}), Value::Null),
    ];
    for fragment in fragments {
        chunks.push(chunk(
            json!({"tool_calls": [{"index": 0, "function": {"arguments": fragment}}]}),
            Value::Null,
        ));
    }
    chunks.push(chunk(json!({}), json!("tool_calls")));
    let mut wire: String = chunks.iter().map(|c| format!("data: {c}\n\n")).collect();
    wire.push_str("data: [DONE]\n\n");
    wire
}

async fn serve_compat_lane(id: Option<&str>, fragments: &[&str]) -> Served {
    let upstream = mock_upstream(sse_template(compat_tool_stream(id, fragments))).await;
    let provider = ProviderEntry::openai_compat(upstream.uri(), crate::test_secret::file_ref("k"));
    serve_chat_stream(entry_router(provider).await).await
}

/// The id the client first saw for the call: the one a later delta must
/// not add to.
fn first_wire_id(served: &Served) -> String {
    let id = served
        .wire
        .iter()
        .find_map(|(_, d)| d["id"].as_str().filter(|s| !s.is_empty()))
        .unwrap_or_else(|| panic!("no delta names an id: {}", served.wire_json()));
    id.to_string()
}

#[tokio::test]
async fn compat_lane_upstream_id_call_assembles_one_id_and_name() {
    // Arrange: an upstream that names its id once, as OpenAI does.

    // Act
    let served = serve_compat_lane(Some(COMPAT_TOOL_ID), &FRAGMENTS).await;

    // Assert
    assert_assembled(&served, COMPAT_TOOL_ID, FULL_ARGUMENTS);
}

#[tokio::test]
async fn compat_lane_id_less_multi_fragment_call_assembles_one_id_and_name() {
    // Arrange: an upstream that never sends an id, so the egress mints one.

    // Act
    let served = serve_compat_lane(None, &FRAGMENTS).await;

    // Assert
    let minted = first_wire_id(&served);
    assert_assembled(&served, &minted, FULL_ARGUMENTS);
}

#[tokio::test]
async fn compat_lane_id_less_zero_argument_call_assembles_one_id_and_name() {
    // Arrange

    // Act
    let served = serve_compat_lane(None, &[EMPTY_ARGUMENTS]).await;

    // Assert
    let minted = first_wire_id(&served);
    assert_assembled(&served, &minted, EMPTY_ARGUMENTS);
}

// ---------------------------------------------------------------------------
// openai-responses lane
// ---------------------------------------------------------------------------

const RESPONSES_CALL_ID: &str = "call_resp_01";

fn responses_tool_stream(fragments: &[&str], arguments: &str) -> String {
    let item = |args: &str, status: &str| {
        json!({"type": "function_call", "id": "fc_1", "call_id": RESPONSES_CALL_ID,
               "name": TOOL_NAME, "arguments": args, "status": status})
    };
    let response = |status: &str, output: Value| {
        json!({"id": "resp_1", "object": "response", "created_at": 1_700_000_000_i64,
               "status": status, "model": UPSTREAM_MODEL, "output": output,
               "usage": {"input_tokens": 3, "output_tokens": 5, "total_tokens": 8}})
    };
    let mut events = vec![
        json!({"type": "response.created", "response": response("in_progress", json!([]))}),
        json!({"type": "response.output_item.added", "output_index": 0,
               "item": item("", "in_progress")}),
    ];
    for fragment in fragments {
        events.push(json!({"type": "response.function_call_arguments.delta",
                           "output_index": 0, "delta": fragment}));
    }
    let done = if fragments.is_empty() { "" } else { arguments };
    events.extend([
        json!({"type": "response.function_call_arguments.done", "output_index": 0,
               "arguments": done}),
        json!({"type": "response.output_item.done", "output_index": 0,
               "item": item(done, "completed")}),
        json!({"type": "response.completed",
               "response": response("completed", json!([item(done, "completed")]))}),
    ]);
    events
        .iter()
        .map(|data| {
            format!(
                "event: {}\ndata: {data}\n\n",
                data["type"].as_str().unwrap()
            )
        })
        .collect()
}

async fn serve_responses_lane(fragments: &[&str], arguments: &str) -> Served {
    let upstream = mock_upstream(sse_template(responses_tool_stream(fragments, arguments))).await;
    let provider = ProviderEntry::openai_responses(crate::test_secret::file_ref("k"))
        .with_openai_responses_auth_kind(routectl_providers::openai_responses::AuthKind::ApiKey)
        .with_openai_responses_base_url(upstream.uri());
    serve_chat_stream(entry_router(provider).await).await
}

#[tokio::test]
async fn responses_lane_multi_fragment_call_assembles_one_id_and_name() {
    // Arrange

    // Act
    let served = serve_responses_lane(&FRAGMENTS, FULL_ARGUMENTS).await;

    // Assert
    assert_assembled(&served, RESPONSES_CALL_ID, FULL_ARGUMENTS);
}

#[tokio::test]
async fn responses_lane_zero_argument_call_assembles_one_id_and_name() {
    // Arrange: no argument delta; the done events carry an empty payload.

    // Act
    let served = serve_responses_lane(&[], EMPTY_ARGUMENTS).await;

    // Assert
    assert_assembled(&served, RESPONSES_CALL_ID, EMPTY_ARGUMENTS);
}

// ---------------------------------------------------------------------------
// bedrock converse lane
// ---------------------------------------------------------------------------

const CONVERSE_TOOL_ID: &str = "tooluse_01";
const BEDROCK_REGION: &str = "us-east-1";
const BEDROCK_MODEL_ID: &str = "us.anthropic.claude-sonnet-4-5";

fn bedrock_key() -> String {
    ["stream", "identity", "key"].join("-")
}

pub(super) fn converse_frame(event_type: &str, payload: &Value) -> Vec<u8> {
    use aws_smithy_types::event_stream::{Header, HeaderValue as EsValue, Message};
    let message = Message::new(payload.to_string().into_bytes())
        .add_header(Header::new(
            ":message-type",
            EsValue::String("event".to_string().into()),
        ))
        .add_header(Header::new(
            ":event-type",
            EsValue::String(event_type.to_string().into()),
        ));
    let mut buf = Vec::new();
    aws_smithy_eventstream::frame::write_message_to(&message, &mut buf).expect("encode frame");
    buf
}

fn converse_tool_stream(inputs: &[&str]) -> Vec<u8> {
    let mut frames = vec![
        ("messageStart", json!({"role": "assistant"})),
        (
            "contentBlockStart",
            json!({"contentBlockIndex": 0,
            "start": {"toolUse": {"toolUseId": CONVERSE_TOOL_ID, "name": TOOL_NAME}}}),
        ),
    ];
    for input in inputs {
        frames.push((
            "contentBlockDelta",
            json!({"contentBlockIndex": 0,
            "delta": {"toolUse": {"input": input}}}),
        ));
    }
    frames.extend([
        ("contentBlockStop", json!({"contentBlockIndex": 0})),
        ("messageStop", json!({"stopReason": "tool_use"})),
        (
            "metadata",
            json!({"usage": {"inputTokens": 3, "outputTokens": 5, "totalTokens": 8},
            "metrics": {"latencyMs": 1}}),
        ),
    ]);
    frames
        .iter()
        .flat_map(|(event_type, payload)| converse_frame(event_type, payload))
        .collect()
}

async fn converse_router(origin: &str) -> Router {
    let text = format!(
        "version = {CURRENT_CONFIG_VERSION}\n\n\
         [providers.{PROVIDER}]\n\
         format = \"bedrock-converse\"\n\
         cloud = {{ name = \"aws\", region = \"{BEDROCK_REGION}\" }}\n\
         credential = \"{key_ref}\"\n\
         auth = \"bearer\"\n\n\
         [models.{NICKNAME}]\n\
         provider = \"{PROVIDER}\"\n\
         upstream = \"{BEDROCK_MODEL_ID}\"\n\n\
         [aliases]\n\
         {ALIAS} = \"{NICKNAME}\"\n\n\
         [retry]\n\
         max_attempts = 1\n",
        key_ref = crate::test_secret::file_ref(&bedrock_key()),
    );
    let config = parse_config(&text).expect("valid bedrock test config");
    let creds = BedrockCreds::BearerKey { key: bedrock_key() };
    let cfg = BedrockConfig {
        id: format!("bedrock:{PROVIDER}"),
        region: BEDROCK_REGION.into(),
        model_id: BEDROCK_MODEL_ID.into(),
        api_shape: BedrockApiShape::Converse,
        creds: creds.clone(),
        user_agent: None,
        header_extras: Vec::new(),
    };
    let resolved = auth::resolve(&creds, BEDROCK_REGION)
        .await
        .expect("bearer creds resolve");
    let provider = BedrockProvider::new(cfg, resolved)
        .expect("canonical region")
        .with_runtime_origin_for_tests(origin);
    let mut router = Router::new(Arc::new(config));
    router.install_resolved_models(BTreeMap::from([(
        NICKNAME.to_string(),
        Arc::new(ResolvedModel::new(
            NICKNAME,
            PROVIDER,
            Arc::new(provider),
            BEDROCK_MODEL_ID,
        )),
    )]));
    router
}

async fn serve_converse_lane(inputs: &[&str]) -> Served {
    let template = ResponseTemplate::new(200).set_body_raw(
        converse_tool_stream(inputs),
        "application/vnd.amazon.eventstream",
    );
    let upstream = mock_upstream(template).await;
    serve_chat_stream(converse_router(&upstream.uri()).await).await
}

#[tokio::test]
async fn converse_lane_multi_fragment_call_assembles_one_id_and_name() {
    // Arrange

    // Act
    let served = serve_converse_lane(&FRAGMENTS).await;

    // Assert
    assert_assembled(&served, CONVERSE_TOOL_ID, FULL_ARGUMENTS);
}

#[tokio::test]
async fn converse_lane_zero_argument_call_assembles_one_id_and_name() {
    // Arrange: a parameterless call that streams no input fragment at all.

    // Act
    let served = serve_converse_lane(&[]).await;

    // Assert
    assert_assembled(&served, CONVERSE_TOOL_ID, EMPTY_ARGUMENTS);
}
