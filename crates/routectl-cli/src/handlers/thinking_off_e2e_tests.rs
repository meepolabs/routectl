//! What an OpenAI-format upstream receives when a client turns thinking off,
//! in each way its own format has, and when it says nothing about thinking:
//! from every client format, whole and streamed, through the real
//! `ingress_handle`. Upstreams are loopback mocks; no test leaves the host.

use serde_json::{Value, json};
use wiremock::ResponseTemplate;

use super::reply_content_e2e_tests::{chat_chunk, request};
use super::zero_detection_tests::{
    Case, Egress, Ingress, case, chat_complete, chat_provider, responses_provider,
    responses_stream, serve_recording, sse, sse_response,
};

#[derive(Clone, Copy, Debug)]
enum Lane {
    Chat,
    ChatMantle,
    ResponsesApiKey,
    ResponsesChatgptOauth,
    ResponsesMantle,
}

impl Lane {
    const ALL: [Self; 5] = [
        Self::Chat,
        Self::ChatMantle,
        Self::ResponsesApiKey,
        Self::ResponsesChatgptOauth,
        Self::ResponsesMantle,
    ];

    const fn is_chat(self) -> bool {
        matches!(self, Self::Chat | Self::ChatMantle)
    }

    fn case(self, client: Ingress, body: Value, streamed: bool) -> Case {
        let answer = match (self.is_chat(), streamed) {
            (true, true) => chat_stream(),
            (true, false) => chat_complete(),
            (false, _) => responses_stream(),
        };
        let mut probe = case("thinking-off", client, body, answer, chat_provider);
        probe.egress = match self {
            Self::Chat => Egress::Entry(chat_provider),
            Self::ChatMantle => Egress::ChatMantle,
            Self::ResponsesApiKey => Egress::Entry(responses_provider),
            Self::ResponsesChatgptOauth => Egress::ResponsesChatgptOauth,
            Self::ResponsesMantle => Egress::ResponsesMantle,
        };
        probe
    }

    /// Everything the body says about thinking on this lane.
    fn said(self, body: &Value) -> Value {
        let key = if self.is_chat() {
            "reasoning_effort"
        } else {
            "reasoning"
        };
        body[key].clone()
    }

    fn off(self) -> Value {
        if self.is_chat() {
            json!("none")
        } else {
            json!({"effort": "none"})
        }
    }
}

fn chat_stream() -> ResponseTemplate {
    let frames = [
        chat_chunk(json!({"role": "assistant", "content": "ok"}), None),
        chat_chunk(json!({}), Some("stop")),
    ];
    sse_response(sse(&frames, true))
}

#[tokio::test]
async fn a_client_that_turns_thinking_off_reaches_an_openai_format_provider_as_none() {
    let rows = [
        (Ingress::Chat, json!({"reasoning_effort": "none"}), true),
        (
            Ingress::Chat,
            json!({"reasoning": {"enabled": false}}),
            true,
        ),
        (Ingress::Chat, json!({"reasoning": {"max_tokens": 0}}), true),
        (
            Ingress::Anthropic,
            json!({"thinking": {"type": "disabled"}}),
            true,
        ),
        (
            Ingress::Responses,
            json!({"reasoning": {"effort": "none"}}),
            true,
        ),
        (
            Ingress::Responses,
            json!({"reasoning": {"effort": "none", "summary": "auto", "context": "all_turns"}}),
            true,
        ),
        (Ingress::Chat, json!({}), false),
        (Ingress::Anthropic, json!({}), false),
        (Ingress::Responses, json!({}), false),
    ];
    for (client, setting, is_off) in rows {
        for lane in Lane::ALL {
            for streamed in [false, true] {
                // Arrange
                let mut body = request(client, streamed);
                for (key, value) in setting.as_object().expect("an object") {
                    body[key] = value.clone();
                }

                // Act
                let probe = lane.case(client, body, streamed);
                let (_router, _client, sent) = serve_recording(&probe).await;

                // Assert
                let row = format!("{client:?} {setting} -> {lane:?}, stream={streamed}");
                assert_eq!(sent.len(), 1, "{row}: one upstream request");
                let sent: Value = serde_json::from_slice(&sent[0]).expect("json body");
                let want = if is_off { lane.off() } else { Value::Null };
                assert_eq!(lane.said(&sent), want, "{row}: {sent}");
            }
        }
    }
}
