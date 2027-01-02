//! A Messages reply with several thinking blocks and several tool calls keeps
//! each one, in order and with its own index, whole and streamed, through
//! anthropic-api and Bedrock Invoke against a mock upstream. A streamed
//! matched stop sequence reaches the closing chunk.

use std::sync::Arc;

use aws_smithy_types::event_stream::{Header, HeaderValue, Message as FrameMessage};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use bytes::Bytes;
use futures::StreamExt;
use routectl_core::{
    ChatChunk, ChatRequest, Provider, ReasoningDetail, StaticToken, test_utils::user_msg,
};
use serde_json::{Value, json};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::anthropic_api::{AnthropicApiConfig, AnthropicApiProvider, AuthKind, CloakConfig};
use crate::bedrock::{
    BedrockApiShape, BedrockConfig, BedrockCreds, BedrockProvider, auth::ResolvedCreds,
};

#[derive(Clone, Copy, Debug)]
enum Lane {
    AnthropicApi,
    BedrockInvoke,
}

const LANES: [Lane; 2] = [Lane::AnthropicApi, Lane::BedrockInvoke];

impl Lane {
    fn provider(self, origin: &str) -> Box<dyn Provider> {
        match self {
            Self::AnthropicApi => Box::new(AnthropicApiProvider::new(AnthropicApiConfig {
                id: "reply-order".into(),
                auth: Arc::new(StaticToken::new("test-key")),
                base_url: origin.into(),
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
                mantle: None,
            })),
            Self::BedrockInvoke => {
                let cfg = BedrockConfig {
                    id: "reply-order-invoke".into(),
                    region: "us-east-1".into(),
                    model_id: "anthropic.claude-opus-4-8".into(),
                    api_shape: BedrockApiShape::Invoke,
                    creds: BedrockCreds::BearerKey {
                        key: "test-key".into(),
                    },
                    user_agent: None,
                    header_extras: Vec::new(),
                };
                let resolved = ResolvedCreds::Bearer {
                    key: "test-key".into(),
                };
                Box::new(
                    BedrockProvider::new(cfg, resolved)
                        .expect("canonical region")
                        .with_runtime_origin_for_tests(origin),
                )
            }
        }
    }

    /// `events` in this lane's stream framing. Invoke also gets a frame of a
    /// type it does not know, which carries nothing for the client.
    fn stream_body(self, events: &[Value]) -> (Vec<u8>, &'static str) {
        match self {
            Self::AnthropicApi => (
                events
                    .iter()
                    .flat_map(|e| format!("data: {e}\n\n").into_bytes())
                    .collect(),
                "text/event-stream",
            ),
            Self::BedrockInvoke => {
                let mut wire = frame("someNewEvent", &json!({}));
                for event in events {
                    let bytes = B64.encode(event.to_string());
                    wire.extend(frame("chunk", &json!({"bytes": bytes})));
                }
                (wire, "application/vnd.amazon.eventstream")
            }
        }
    }

    async fn stream(self, events: &[Value]) -> Vec<ChatChunk> {
        let (body, content_type) = self.stream_body(events);
        let server = serve(ResponseTemplate::new(200).set_body_raw(body, content_type)).await;
        self.provider(&server.uri())
            .stream(request())
            .await
            .expect("stream opens")
            .map(|chunk| chunk.expect("stream decodes"))
            .collect()
            .await
    }
}

async fn serve(reply: ResponseTemplate) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(reply)
        .mount(&server)
        .await;
    server
}

fn frame(event_type: &str, payload: &Value) -> Vec<u8> {
    let string = |s: &str| HeaderValue::String(s.to_string().into());
    let message = FrameMessage::new(Bytes::from(payload.to_string()))
        .add_header(Header::new(":message-type", string("event")))
        .add_header(Header::new(":event-type", string(event_type)));
    let mut wire = Vec::new();
    aws_smithy_eventstream::frame::write_message_to(&message, &mut wire).expect("frame encodes");
    wire
}

fn request() -> ChatRequest {
    ChatRequest {
        model: "claude-opus-4-8".into(),
        messages: vec![user_msg("list both folders")].into(),
        max_tokens: Some(64),
        ..Default::default()
    }
}

/// The parts of a reply a client reads, without the generated ids and time.
#[derive(Debug, PartialEq)]
struct Reply {
    /// Index, text and signature of each thinking block.
    reasoning: Vec<(Option<u32>, Value, Value)>,
    text: String,
    /// Index, id, name and arguments of each call.
    calls: Vec<(u64, String, String, String)>,
    finish_reason: Option<String>,
}

fn reasoning(details: &[ReasoningDetail]) -> Vec<(Option<u32>, Value, Value)> {
    details
        .iter()
        .map(|d| {
            (
                d.index,
                d.payload["text"].clone(),
                d.payload["signature"].clone(),
            )
        })
        .collect()
}

fn string(value: &Value) -> String {
    value.as_str().expect("string member").to_string()
}

fn expected_reply() -> Reply {
    let call = |index, id: &str, arguments: &str| {
        (index, id.to_string(), "ls".to_string(), arguments.into())
    };
    Reply {
        reasoning: vec![
            (Some(0), json!("two folders"), json!("sig-first")),
            (Some(1), json!("src before docs"), json!("sig-second")),
        ],
        text: "listing".into(),
        calls: vec![
            call(0, "toolu_1", r#"{"dir":"src"}"#),
            call(1, "toolu_2", r#"{"dir":"docs"}"#),
        ],
        finish_reason: Some("tool_calls".into()),
    }
}

#[tokio::test]
async fn a_whole_reply_keeps_every_thinking_block_and_call_in_order_on_both_lanes() {
    let calls = [
        json!({"type": "tool_use", "id": "toolu_1", "name": "ls", "input": {"dir": "src"}}),
        json!({"type": "tool_use", "id": "toolu_2", "name": "ls", "input": {"dir": "docs"}}),
    ];
    let content = json!([
        {"type": "thinking", "thinking": "two folders", "signature": "sig-first"},
        {"type": "thinking", "thinking": "src before docs", "signature": "sig-second"},
        {"type": "text", "text": "listing"},
        calls[0],
        calls[1],
    ]);
    for lane in LANES {
        // Arrange
        let server = serve(ResponseTemplate::new(200).set_body_json(json!({
            "id": "msg_1", "type": "message", "role": "assistant", "model": "m",
            "content": content, "stop_reason": "tool_use", "stop_sequence": null,
            "usage": {"input_tokens": 3, "output_tokens": 9},
        })))
        .await;

        // Act
        let response = lane
            .provider(&server.uri())
            .complete(request())
            .await
            .expect("reply parses");

        // Assert
        let choice = &response.choices[0];
        let parts = serde_json::to_value(&choice.message.content).expect("content serializes");
        let parts_of = |kind: &str| -> Vec<Value> {
            let parts = parts.as_array().expect("typed parts").iter();
            parts.filter(|p| p["type"] == kind).cloned().collect()
        };
        let reply = Reply {
            reasoning: reasoning(&choice.message.reasoning_details),
            text: parts_of("text")
                .iter()
                .map(|p| string(&p["text"]))
                .collect(),
            calls: (0u64..)
                .zip(choice.message.tool_calls.iter().flatten())
                .map(|(index, call)| {
                    let function = &call["function"];
                    (
                        index,
                        string(&call["id"]),
                        string(&function["name"]),
                        string(&function["arguments"]),
                    )
                })
                .collect(),
            finish_reason: choice.finish_reason.clone(),
        };
        assert_eq!(reply, expected_reply(), "{lane:?}");
        assert_eq!(parts_of("tool_use"), calls, "{lane:?}: typed calls");
    }
}

fn message_start() -> Value {
    json!({"type": "message_start", "message": {
        "id": "msg_1", "type": "message", "role": "assistant", "model": "m", "content": [],
        "stop_reason": null, "stop_sequence": null,
        "usage": {"input_tokens": 3, "output_tokens": 1}}})
}

/// The events of one content block at `index`: its opener, `deltas`, its stop.
fn block_events(index: u32, opener: Value, deltas: Vec<Value>) -> Vec<Value> {
    let mut events =
        vec![json!({"type": "content_block_start", "index": index, "content_block": opener})];
    events.extend(
        deltas
            .into_iter()
            .map(|delta| json!({"type": "content_block_delta", "index": index, "delta": delta})),
    );
    events.push(json!({"type": "content_block_stop", "index": index}));
    events
}

fn thinking_events(index: u32, fragments: [&str; 2], signature: &str) -> Vec<Value> {
    let mut deltas: Vec<Value> = fragments
        .iter()
        .map(|text| json!({"type": "thinking_delta", "thinking": text}))
        .collect();
    deltas.push(json!({"type": "signature_delta", "signature": signature}));
    block_events(
        index,
        json!({"type": "thinking", "thinking": "", "signature": ""}),
        deltas,
    )
}

fn call_events(index: u32, id: &str, fragments: [&str; 2]) -> Vec<Value> {
    block_events(
        index,
        json!({"type": "tool_use", "id": id, "name": "ls", "input": {}}),
        fragments
            .iter()
            .map(|json| json!({"type": "input_json_delta", "partial_json": json}))
            .collect(),
    )
}

/// The reply a client assembles from `chunks`: thinking from the structured
/// details, each call from the fragments that share its index.
fn assembled(chunks: &[ChatChunk]) -> Reply {
    let mut reply = Reply {
        reasoning: Vec::new(),
        text: String::new(),
        calls: Vec::new(),
        finish_reason: None,
    };
    for choice in chunks.iter().flat_map(|chunk| &chunk.choices) {
        let delta = &choice.delta;
        reply.reasoning.extend(reasoning(&delta.reasoning_details));
        reply
            .text
            .push_str(delta.content.as_deref().unwrap_or_default());
        for call in delta.tool_calls.iter().flatten() {
            let index = call["index"].as_u64().expect("call index");
            let function = &call["function"];
            let arguments = string(&function["arguments"]);
            match reply.calls.iter_mut().find(|known| known.0 == index) {
                Some(known) => known.3.push_str(&arguments),
                None => reply.calls.push((
                    index,
                    string(&call["id"]),
                    string(&function["name"]),
                    arguments,
                )),
            }
        }
        if choice.finish_reason.is_some() {
            reply.finish_reason.clone_from(&choice.finish_reason);
        }
    }
    reply
}

/// The ping between the blocks carries nothing and shifts no index.
#[tokio::test]
async fn a_streamed_reply_keeps_every_thinking_block_and_call_in_order_on_both_lanes() {
    let events: Vec<Value> = [
        vec![message_start()],
        thinking_events(0, ["two ", "folders"], "sig-first"),
        vec![json!({"type": "ping"})],
        thinking_events(1, ["src before ", "docs"], "sig-second"),
        block_events(
            2,
            json!({"type": "text", "text": ""}),
            vec![json!({"type": "text_delta", "text": "listing"})],
        ),
        call_events(3, "toolu_1", [r#"{"dir":"#, r#""src"}"#]),
        call_events(4, "toolu_2", [r#"{"dir":"#, r#""docs"}"#]),
        vec![
            json!({"type": "message_delta",
                   "delta": {"stop_reason": "tool_use", "stop_sequence": null},
                   "usage": {"output_tokens": 9}}),
            json!({"type": "message_stop"}),
        ],
    ]
    .concat();
    for lane in LANES {
        // Act
        let chunks = lane.stream(&events).await;

        // Assert
        assert_eq!(assembled(&chunks), expected_reply(), "{lane:?}");
    }
}

/// The matched sequence rides the closing chunk only when it is why the
/// turn stopped: a stray value beside `end_turn` is not reported.
#[tokio::test]
async fn a_streamed_stop_sequence_is_reported_only_when_it_ended_the_turn() {
    let rows = [
        ("matched", "stop_sequence", Some("</answer>")),
        ("stray value", "end_turn", None),
    ];
    for lane in LANES {
        for (name, stop_reason, expected) in rows {
            // Arrange
            let events = [
                message_start(),
                json!({"type": "message_delta",
                       "delta": {"stop_reason": stop_reason, "stop_sequence": "</answer>"},
                       "usage": {"output_tokens": 2}}),
                json!({"type": "message_stop"}),
            ];

            // Act
            let chunks = lane.stream(&events).await;

            // Assert
            let closing = &chunks.last().expect("closing chunk").choices[0];
            assert_eq!(
                closing.finish_reason.as_deref(),
                Some("stop"),
                "{lane:?} / {name}"
            );
            assert_eq!(
                closing.matched_stop_sequence.as_deref(),
                expected,
                "{lane:?} / {name}"
            );
        }
    }
}
