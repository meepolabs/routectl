//! The next turn of a Messages client whose last reply, streamed from Bedrock
//! Converse, held thinking: what the client was shown, and what the next
//! Converse request holds when the client sends it back with the result of its
//! tool call. Every request runs through the real `ingress_handle`. Upstreams
//! are loopback mocks; no test leaves the host.

use serde_json::{Value, json};
use wiremock::ResponseTemplate;

use super::reply_content_e2e_tests::{messages_reply, request};
use super::stream_tool_identity_tests::converse_frame;
use super::zero_detection_tests::{
    BedrockShape, Case, Egress, Ingress, bedrock_case, event_payloads, serve_recording,
};

const MODEL_ID: &str = "openai.gpt-oss-120b-1:0";

/// Thinking, signed when `signature` is given, then a tool call.
fn thinks_then_calls(signature: Option<&str>) -> ResponseTemplate {
    let delta = |index: u64, delta: Value| {
        (
            "contentBlockDelta",
            json!({"contentBlockIndex": index, "delta": delta}),
        )
    };
    let stop = |index: u64| ("contentBlockStop", json!({"contentBlockIndex": index}));
    let mut frames = vec![
        ("messageStart", json!({"role": "assistant"})),
        delta(0, json!({"reasoningContent": {"text": "look "}})),
        delta(0, json!({"reasoningContent": {"text": "it up"}})),
    ];
    frames.extend(signature.map(|sig| delta(0, json!({"reasoningContent": {"signature": sig}}))));
    frames.extend([
        stop(0),
        (
            "contentBlockStart",
            json!({"contentBlockIndex": 1,
                   "start": {"toolUse": {"toolUseId": "call_a", "name": "look"}}}),
        ),
        delta(1, json!({"toolUse": {"input": "{\"q\":\"x\"}"}})),
        stop(1),
        ("messageStop", json!({"stopReason": "tool_use"})),
        (
            "metadata",
            json!({"usage": {"inputTokens": 3, "outputTokens": 9, "totalTokens": 12},
                   "metrics": {"latencyMs": 1}}),
        ),
    ]);
    let wire: Vec<u8> = frames
        .iter()
        .flat_map(|(kind, payload)| converse_frame(kind, payload))
        .collect();
    ResponseTemplate::new(200).set_body_raw(wire, "application/vnd.amazon.eventstream")
}

fn turn(messages: Value, signature: Option<&str>) -> Case {
    let mut body = request(Ingress::Anthropic, true);
    body["messages"] = messages;
    body["tools"] = json!([{"name": "look", "input_schema": {"type": "object"}}]);
    let upstream = thinks_then_calls(signature);
    let mut case = bedrock_case("thinking-replay", BedrockShape::Converse, body, upstream);
    case.egress = Egress::Bedrock {
        shape: BedrockShape::Converse,
        model_id: MODEL_ID,
    };
    case
}

/// The signature the stream closes its thinking block with.
fn streamed_signatures(client: &[u8]) -> Vec<Value> {
    event_payloads(client)
        .into_iter()
        .filter(|event| event["delta"]["type"] == "signature_delta")
        .map(|event| event["delta"]["signature"].clone())
        .collect()
}

#[tokio::test]
async fn thinking_sent_back_to_converse_holds_a_signature_only_when_the_model_signed_it() {
    for (signature, shown, sent_back) in [
        (None, "", json!({"text": "look it up"})),
        (
            Some("c2ln+/=="),
            "c2ln+/==",
            json!({"text": "look it up", "signature": "c2ln+/=="}),
        ),
    ] {
        // Arrange
        let user = json!({"role": "user", "content": "hi"});
        let (_, client, _) = serve_recording(&turn(json!([user]), signature)).await;
        assert_eq!(streamed_signatures(&client), [shown], "{signature:?}");
        let (reply, ..) = messages_reply(&client, true);
        assert_eq!(
            reply[0],
            json!({"type": "thinking", "thinking": "look it up", "signature": shown})
        );

        // Act
        let history = json!([user, {"role": "assistant", "content": reply},
            {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "call_a", "content": "19 C"}]}]);
        let (_, _, sent) = serve_recording(&turn(history, signature)).await;

        // Assert
        assert_eq!(sent.len(), 1, "{signature:?}");
        let wire: Value = serde_json::from_slice(&sent[0]).expect("JSON");
        let assistant = &wire["messages"][1]["content"];
        assert_eq!(
            assistant[0],
            json!({"reasoningContent": {"reasoningText": sent_back}}),
            "{signature:?}"
        );
        assert_eq!(
            assistant[1]["toolUse"]["toolUseId"], "call_a",
            "{signature:?}"
        );
    }
}
