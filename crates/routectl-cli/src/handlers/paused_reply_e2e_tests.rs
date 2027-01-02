//! A turn Claude paused, as each client receives it from every lane that
//! speaks to Claude, whole and streamed. Every request runs through the real
//! `ingress_handle`. Upstreams are loopback mocks; no test leaves the host.

use routectl_providers::anthropic_api::AuthKind;
use routectl_router::ProviderEntry;
use serde_json::{Value, json};
use wiremock::ResponseTemplate;

use super::reply_content_e2e_tests::{
    messages_body, messages_frames, messages_reply, received, request,
};
use super::reply_lane_content_e2e_tests::MessagesLane;
use super::stream_tool_identity_tests::converse_frame;
use super::zero_detection_tests::{
    BedrockShape, Case, Egress, Ingress, anthropic_provider, bedrock_case, event_payloads,
};

const LANES: [&str; 4] = ["direct", "mantle", "invoke", "converse"];

/// `client` asking `lane`, which answers `text` ended by `stop`.
pub(super) fn ended(lane: &str, client: Ingress, streamed: bool, stop: &str) -> Case {
    if lane == "converse" {
        let upstream = converse(streamed, stop);
        let body = request(client, streamed);
        let mut probe = bedrock_case(lane, BedrockShape::Converse, body, upstream);
        probe.ingress = client;
        return probe;
    }
    let messages = if lane == "invoke" {
        MessagesLane::BedrockInvoke
    } else {
        MessagesLane::AnthropicApi
    };
    let blocks = [json!({"type": "text", "text": "Looking."})];
    let whole = messages_body(&blocks, (stop, Value::Null));
    let frames = messages_frames(&blocks, (stop, Value::Null));
    let mut probe = messages.answering(client, streamed, &whole, &frames);
    match lane {
        "mantle" => probe.egress = Egress::AnthropicMantle,
        "login" => probe.egress = Egress::Entry(anthropic_login),
        _ => {}
    }
    probe
}

/// The Anthropic API with the credential sent as a login's bearer token.
fn anthropic_login(base: &str) -> ProviderEntry {
    anthropic_provider(base).with_auth_kind(AuthKind::OauthBearer)
}

fn converse(streamed: bool, stop: &str) -> ResponseTemplate {
    let usage = json!({"inputTokens": 3, "outputTokens": 9, "totalTokens": 12});
    if !streamed {
        return ResponseTemplate::new(200).set_body_json(json!({
            "output": {"message": {"role": "assistant", "content": [{"text": "Looking."}]}},
            "stopReason": stop, "usage": usage}));
    }
    let frames = [
        ("messageStart", json!({"role": "assistant"})),
        (
            "contentBlockDelta",
            json!({"contentBlockIndex": 0, "delta": {"text": "Looking."}}),
        ),
        ("contentBlockStop", json!({"contentBlockIndex": 0})),
        ("messageStop", json!({"stopReason": stop})),
        (
            "metadata",
            json!({"usage": usage, "metrics": {"latencyMs": 1}}),
        ),
    ];
    let wire: Vec<u8> = frames
        .iter()
        .flat_map(|(kind, payload)| converse_frame(kind, payload))
        .collect();
    ResponseTemplate::new(200).set_body_raw(wire, "application/vnd.amazon.eventstream")
}

/// The name of the event that ended a Responses reply, empty for a whole one,
/// and the response it holds.
pub(super) fn ending(client: &[u8], streamed: bool) -> (String, Value) {
    if !streamed {
        let response = serde_json::from_slice(client).expect("response");
        return (String::new(), response);
    }
    let last = event_payloads(client).pop().expect("an event");
    let name = last["type"].as_str().expect("type").to_owned();
    (name, last["response"].clone())
}

/// A Responses client is told that a paused turn is not finished, by the
/// status and by the name of the event that ends a stream.
#[tokio::test]
async fn a_paused_claude_turn_reaches_a_responses_client_as_incomplete() {
    for lane in LANES {
        for streamed in [false, true] {
            // Act
            let probe = ended(lane, Ingress::Responses, streamed, "pause_turn");
            let client = received(&probe).await;

            // Assert
            let context = format!("{lane}, streamed={streamed}");
            let (name, response) = ending(&client, streamed);
            let event = if streamed { "response.incomplete" } else { "" };
            assert_eq!(name, event, "{context}");
            assert_eq!(response["status"], "incomplete", "{context}");
            assert_eq!(
                response["incomplete_details"],
                json!({"reason": "pause_turn"}),
                "{context}"
            );
            assert_eq!(
                response["output"][0]["content"][0]["text"], "Looking.",
                "{context}"
            );
        }
    }
}

/// A search Claude paused in has no result yet, so it reads as incomplete.
#[tokio::test]
async fn a_search_open_when_claude_paused_is_incomplete() {
    let blocks = [
        json!({"type": "text", "text": "Looking."}),
        json!({"type": "server_tool_use", "id": "srvtoolu_1", "name": "web_search",
               "input": {"query": "q"}}),
    ];
    let stop = ("pause_turn", Value::Null);
    let whole = messages_body(&blocks, stop.clone());
    let frames = messages_frames(&blocks, stop);
    for streamed in [false, true] {
        // Act
        let lane = MessagesLane::AnthropicApi;
        let probe = lane.answering(Ingress::Responses, streamed, &whole, &frames);
        let client = received(&probe).await;

        // Assert
        let (name, response) = ending(&client, streamed);
        assert_eq!(name, if streamed { "response.incomplete" } else { "" });
        let output = response["output"].as_array().expect("output");
        let kinds: Vec<&Value> = output.iter().map(|item| &item["type"]).collect();
        assert_eq!(kinds, ["message", "web_search_call"], "streamed={streamed}");
        assert_eq!(output[1]["status"], "incomplete", "streamed={streamed}");
    }
}

/// A Messages client reads the pause as Claude wrote it, and a Chat client
/// the finish it has for any reason its format does not know.
#[tokio::test]
async fn a_messages_client_reads_the_pause_and_a_chat_client_a_stop() {
    for lane in LANES {
        for streamed in [false, true] {
            // Act
            let to_messages = ended(lane, Ingress::Anthropic, streamed, "pause_turn");
            let to_messages = received(&to_messages).await;
            let to_chat = received(&ended(lane, Ingress::Chat, streamed, "pause_turn")).await;

            // Assert
            let context = format!("{lane}, streamed={streamed}");
            let (_, stop, _) = messages_reply(&to_messages, streamed);
            assert_eq!(stop, "pause_turn", "{context}");
            let finish = if streamed {
                let chunks = event_payloads(&to_chat);
                let mut finishes = chunks
                    .iter()
                    .map(|chunk| chunk["choices"][0]["finish_reason"].clone());
                finishes.find(|f| !f.is_null()).expect("finish")
            } else {
                let body: Value = serde_json::from_slice(&to_chat).expect("completion");
                body["choices"][0]["finish_reason"].clone()
            };
            assert_eq!(finish, "stop", "{context}");
        }
    }
}
