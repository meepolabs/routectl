//! The Invoke 4xx WARN for a body carrying mid-conversation system turns:
//! driven through `complete()` and `stream()` against a mock upstream, so
//! the line is pinned on the send path rather than on the helper alone.

use routectl_core::{ChatRequest, Message, MessageContent, Provider, Role, SystemContent};
use routectl_testkit::{CapturedEvent, with_capture};
use serde_json::json;
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::{BedrockApiShape, BedrockConfig, BedrockCreds, BedrockProvider, auth};

const COUNT_FIELD: &str = "system_role_turn_count";

async fn upstream(status: u16) -> MockServer {
    let server = MockServer::start().await;
    let body = if status < 400 {
        json!({"id": "msg_1", "type": "message", "role": "assistant", "model": "m",
            "content": [{"type": "text", "text": "ok"}], "stop_reason": "end_turn",
            "usage": {"input_tokens": 1, "output_tokens": 1}})
    } else {
        json!({"message": "rejected"})
    };
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(status).set_body_json(body))
        .mount(&server)
        .await;
    server
}

async fn provider(server: &MockServer, shape: BedrockApiShape) -> BedrockProvider {
    let creds = BedrockCreds::BearerKey {
        key: "system-turn-log-test-key".into(),
    };
    let cfg = BedrockConfig {
        id: "bedrock-system-turn-log".into(),
        region: "us-east-1".into(),
        model_id: "us.anthropic.claude-sonnet-5".into(),
        api_shape: shape,
        creds: creds.clone(),
        user_agent: None,
        header_extras: Vec::new(),
    };
    let resolved = auth::resolve(&creds, "us-east-1").await.expect("resolve");
    let mut provider = BedrockProvider::new(cfg, resolved).expect("canonical region");
    provider.client =
        crate::http_client::build_no_redirect(None, &server.uri()).expect("loopback client");
    provider.runtime_origin = server.uri();
    provider
}

fn turn(role: Role, text: &str) -> Message {
    Message {
        refusal: None,
        role,
        content: MessageContent::Text(text.into()),
        reasoning: None,
        reasoning_details: vec![],
        name: None,
        tool_call_id: None,
        tool_calls: None,
        extras: serde_json::Map::new(),
    }
}

/// A top-level system and, when `with_turn`, a mid-conversation system turn
/// before an assistant turn, a position the wire accepts.
fn request(with_turn: bool, betas: &[&str]) -> ChatRequest {
    let mut messages = vec![turn(Role::User, "hi")];
    if with_turn {
        messages.push(turn(Role::System, "note"));
    }
    messages.push(turn(Role::Assistant, "ok"));
    messages.push(turn(Role::User, "again"));
    ChatRequest {
        model: "claude".into(),
        system: Some(SystemContent::Text("rules".into())),
        messages: messages.into(),
        max_tokens: Some(16),
        anthropic_beta: betas.iter().map(|f| (*f).to_string()).collect(),
        ..Default::default()
    }
}

fn logged(events: &[CapturedEvent]) -> Vec<&CapturedEvent> {
    events
        .iter()
        .filter(|e| e.field(COUNT_FIELD).is_some())
        .collect()
}

async fn complete_events(
    status: u16,
    shape: BedrockApiShape,
    req: ChatRequest,
) -> Vec<CapturedEvent> {
    let server = upstream(status).await;
    let provider = provider(&server, shape).await;
    let (_, events) = with_capture(provider.complete(req)).await;
    events
}

#[tokio::test]
async fn an_invoke_4xx_on_a_body_with_a_system_turn_logs_the_count_and_beta() {
    for status in [400, 404] {
        let events = complete_events(
            status,
            BedrockApiShape::Invoke,
            request(
                true,
                &[routectl_core::identity::anthropic::MID_CONVERSATION_SYSTEM_BETA],
            ),
        )
        .await;

        let lines = logged(&events);
        assert_eq!(lines.len(), 1, "{status}: {events:?}");
        assert_eq!(lines[0].level, tracing::Level::WARN);
        assert_eq!(lines[0].field("status"), Some(status.to_string().as_str()));
        assert_eq!(lines[0].field(COUNT_FIELD), Some("1"));
        assert_eq!(
            lines[0].field("has_mid_conversation_system_beta"),
            Some("true")
        );
    }
}

#[tokio::test]
async fn an_invoke_stream_4xx_on_a_body_with_a_system_turn_logs_the_count() {
    let server = upstream(400).await;
    let provider = provider(&server, BedrockApiShape::Invoke).await;

    let (result, events) = with_capture(provider.stream(request(true, &[]))).await;

    assert!(result.is_err());
    let lines = logged(&events);
    assert_eq!(lines.len(), 1, "{events:?}");
    assert_eq!(lines[0].field(COUNT_FIELD), Some("1"));
    assert_eq!(
        lines[0].field("has_mid_conversation_system_beta"),
        Some("false")
    );
}

#[tokio::test]
async fn the_system_turn_4xx_line_is_silent_without_both_conditions() {
    let rows: [(&str, u16, BedrockApiShape, bool); 5] = [
        ("4xx, no system turn", 400, BedrockApiShape::Invoke, false),
        ("2xx with a system turn", 200, BedrockApiShape::Invoke, true),
        ("5xx with a system turn", 500, BedrockApiShape::Invoke, true),
        ("429 with a system turn", 429, BedrockApiShape::Invoke, true),
        ("converse 4xx", 400, BedrockApiShape::Converse, true),
    ];
    for (name, status, shape, with_turn) in rows {
        let events = complete_events(status, shape, request(with_turn, &[])).await;

        assert!(logged(&events).is_empty(), "{name}: {events:?}");
    }
}
