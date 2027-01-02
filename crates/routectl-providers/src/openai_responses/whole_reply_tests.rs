//! A whole reply keeps its text, and its calls keep their order among
//! themselves, whether the terminal body lists the items or leaves them to
//! the item done events.

use routectl_core::{ChatRequest, Provider};
use serde_json::{Value, json};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::scratch_jar_test_support::provider_with_scratch_jar;
use super::{AuthKind, OpenAiResponsesConfig, OpenAiResponsesProvider};

fn provider(base_url: &str, auth_kind: AuthKind) -> OpenAiResponsesProvider {
    let mut cfg = OpenAiResponsesConfig::new("openai-responses:whole-reply", "literal:test");
    cfg.base_url = base_url.to_string();
    cfg.account_id = Some("acct-uuid".into());
    cfg.auth_kind = auth_kind;
    provider_with_scratch_jar(cfg)
}

fn request() -> ChatRequest {
    serde_json::from_value(json!({
        "model": "gpt-test",
        "messages": [{"role": "user", "content": "ping"}]
    }))
    .expect("request")
}

/// A message, a call with arguments, then a zero-argument call.
fn output_items() -> Vec<Value> {
    vec![
        json!({"type": "message", "id": "msg_1", "role": "assistant",
               "content": [{"type": "output_text", "text": "checking both"}]}),
        json!({"type": "function_call", "id": "fc_1", "call_id": "call_a",
               "name": "lookup", "arguments": "{\"q\":\"x\"}"}),
        json!({"type": "function_call", "id": "fc_2", "call_id": "call_b",
               "name": "now", "arguments": ""}),
    ]
}

/// Every item finishing in output order, then a terminal body listing
/// `body_output`.
fn finished_stream(items: &[Value], body_output: &[Value]) -> String {
    let done = items.iter().enumerate().map(|(index, item)| {
        json!({"type": "response.output_item.done", "output_index": index, "item": item})
    });
    let completed = json!({
        "type": "response.completed",
        "response": {"id": "resp_1", "status": "completed", "model": "gpt-test",
                     "output": body_output}
    });
    done.chain([completed])
        .map(|event| format!("data: {event}\n\n"))
        .collect()
}

#[tokio::test]
async fn a_whole_reply_keeps_its_text_and_the_order_among_its_calls() {
    let items = output_items();
    // (row, the items the terminal body lists)
    let rows = [
        ("listed by the terminal body", items.clone()),
        ("only in the item done events", Vec::new()),
    ];
    for (row, body_output) in &rows {
        for auth_kind in [
            AuthKind::ApiKey,
            AuthKind::ChatgptOauth,
            AuthKind::BedrockMantle,
        ] {
            // Arrange
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .insert_header("content-type", "text/event-stream")
                        .set_body_string(finished_stream(&items, body_output)),
                )
                .mount(&server)
                .await;

            // Act
            let resp = provider(&server.uri(), auth_kind)
                .complete(request())
                .await
                .expect("complete");

            // Assert
            let choice = &resp.choices[0];
            let message = serde_json::to_value(&choice.message).expect("serialize");
            assert_eq!(
                message["tool_calls"],
                json!([
                    {"id": "call_a", "type": "function",
                     "function": {"name": "lookup", "arguments": "{\"q\":\"x\"}"}},
                    {"id": "call_b", "type": "function",
                     "function": {"name": "now", "arguments": "{}"}}
                ]),
                "tool_calls, {row}, {auth_kind:?}"
            );
            let (calls, other): (Vec<&Value>, Vec<&Value>) = message["content"]
                .as_array()
                .expect("content parts")
                .iter()
                .partition(|part| part["type"] == "tool_use");
            assert_eq!(
                other,
                [&json!({"type": "text", "text": "checking both"})],
                "text, {row}, {auth_kind:?}"
            );
            assert_eq!(
                calls,
                [
                    &json!({"type": "tool_use", "id": "call_a", "name": "lookup",
                            "input": {"q": "x"}}),
                    &json!({"type": "tool_use", "id": "call_b", "name": "now", "input": {}}),
                ],
                "tool_use parts, {row}, {auth_kind:?}"
            );
            assert_eq!(
                choice.finish_reason.as_deref(),
                Some("tool_calls"),
                "{row}, {auth_kind:?}"
            );
        }
    }
}
