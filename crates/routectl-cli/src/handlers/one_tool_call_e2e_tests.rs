//! What each upstream receives when a client asks for one tool call at a
//! time, allows several, or says nothing, from every client format to every
//! provider and auth surface, through the real `ingress_handle`. Upstreams
//! are loopback mocks; no test leaves the host.

use std::collections::BTreeMap;

use serde_json::{Value, json};
use wiremock::ResponseTemplate;

use super::zero_detection_tests::{
    ALIAS, BedrockShape, Case, Egress, Ingress, PROVIDER, UPSTREAM, anthropic_complete,
    anthropic_provider, bedrock_case, case, chat_complete, chat_provider, converse_complete,
    deepseek_model, responses_provider, responses_stream, serve_recording,
};

const CLIENTS: [Ingress; 3] = [Ingress::Anthropic, Ingress::Chat, Ingress::Responses];

/// What the client says about parallel tool calls, in its own format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Choice {
    Unstated,
    OneCall,
    Allowed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Lane {
    AnthropicApi,
    AnthropicMantle,
    BedrockInvoke,
    BedrockConverse,
    Chat,
    ChatDeepseek,
    ChatMantle,
    ResponsesApiKey,
    ResponsesChatgptOauth,
    ResponsesMantle,
    Gemini,
}

impl Lane {
    const ALL: [Self; 11] = [
        Self::AnthropicApi,
        Self::AnthropicMantle,
        Self::BedrockInvoke,
        Self::BedrockConverse,
        Self::Chat,
        Self::ChatDeepseek,
        Self::ChatMantle,
        Self::ResponsesApiKey,
        Self::ResponsesChatgptOauth,
        Self::ResponsesMantle,
        Self::Gemini,
    ];

    fn case(self, client: Ingress, body: Value) -> Case {
        let on = |upstream: ResponseTemplate, egress: Egress| {
            let mut probe = case("one-call", client, body.clone(), upstream, chat_provider);
            probe.egress = egress;
            probe
        };
        let bedrock = |shape, upstream| {
            let mut probe = bedrock_case("one-call", shape, body.clone(), upstream);
            probe.ingress = client;
            probe
        };
        match self {
            Self::AnthropicApi => on(anthropic_complete(), Egress::Entry(anthropic_provider)),
            Self::AnthropicMantle => on(anthropic_complete(), Egress::AnthropicMantle),
            Self::BedrockInvoke => bedrock(BedrockShape::Invoke, anthropic_complete()),
            Self::BedrockConverse => bedrock(BedrockShape::Converse, converse_complete()),
            Self::Chat => on(chat_complete(), Egress::Entry(chat_provider)),
            Self::ChatDeepseek => {
                let mut probe = on(chat_complete(), Egress::Entry(chat_provider));
                probe.model = deepseek_model;
                probe
            }
            Self::ChatMantle => on(chat_complete(), Egress::ChatMantle),
            Self::ResponsesApiKey => on(responses_stream(), Egress::Entry(responses_provider)),
            Self::ResponsesChatgptOauth => on(responses_stream(), Egress::ResponsesChatgptOauth),
            Self::ResponsesMantle => on(responses_stream(), Egress::ResponsesMantle),
            Self::Gemini => on(gemini_complete(), Egress::Entry(gemini_provider)),
        }
    }
}

fn gemini_provider(base: &str) -> routectl_router::ProviderEntry {
    routectl_router::ProviderEntry::gemini(crate::test_secret::file_ref("k")).with_base_url(base)
}

fn gemini_complete() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "candidates": [{"content": {"role": "model", "parts": [{"text": "ok"}]},
                        "finishReason": "STOP", "index": 0}],
        "usageMetadata": {"promptTokenCount": 3, "candidatesTokenCount": 1, "totalTokenCount": 4}
    }))
}

/// `client`'s own request with two tools it may pick from.
fn request(client: Ingress, choice: Choice) -> Value {
    let schema = json!({"type": "object", "properties": {"q": {"type": "string"}}});
    let names = ["lookup", "store"];
    let mut body = match client {
        Ingress::Anthropic => json!({"model": ALIAS, "max_tokens": 64,
            "messages": [{"role": "user", "content": "hi"}],
            "tools": names.map(|n| json!({"name": n, "input_schema": schema})),
            "tool_choice": {"type": "auto"}}),
        Ingress::Chat => json!({"model": ALIAS, "max_tokens": 64,
            "messages": [{"role": "user", "content": "hi"}],
            "tools": names.map(|n| json!({"type": "function",
                "function": {"name": n, "parameters": schema}})),
            "tool_choice": "auto"}),
        Ingress::Responses => json!({"model": ALIAS, "input": "hi",
            "tools": names.map(|n| json!({"type": "function", "name": n, "parameters": schema})),
            "tool_choice": "auto"}),
    };
    let parallel = match choice {
        Choice::Unstated => return body,
        Choice::OneCall => false,
        Choice::Allowed => true,
    };
    match client {
        Ingress::Anthropic => {
            body["tool_choice"]["disable_parallel_tool_use"] = json!(!parallel);
        }
        Ingress::Chat | Ingress::Responses => body["parallel_tool_calls"] = json!(parallel),
    }
    body
}

/// The one body `lane`'s upstream received, as sent.
async fn upstream_body(lane: Lane, client: Ingress, choice: Choice) -> String {
    let (_router, _client, mut sent) =
        serve_recording(&lane.case(client, request(client, choice))).await;
    assert_eq!(
        sent.len(),
        1,
        "{client:?} -> {lane:?}: one upstream request"
    );
    String::from_utf8(sent.remove(0)).expect("utf-8 body")
}

/// `unstated`, the body of the same request without the setting, with the
/// one member `lane` writes for `choice`.
fn expected(lane: Lane, client: Ingress, choice: Choice, unstated: &str) -> Value {
    let mut body: Value = serde_json::from_str(unstated).expect("json body");
    match (lane, choice) {
        (_, Choice::Unstated) | (Lane::BedrockConverse | Lane::Gemini, _) => {}
        (Lane::AnthropicApi | Lane::AnthropicMantle | Lane::BedrockInvoke, _) => {
            // A Messages client's own object is forwarded as written.
            if choice == Choice::OneCall || client == Ingress::Anthropic {
                body["tool_choice"]["disable_parallel_tool_use"] = json!(choice == Choice::OneCall);
            }
        }
        (Lane::Chat | Lane::ChatDeepseek | Lane::ChatMantle, _) => {
            // `true` is the default there; only a Chat client's own is sent.
            if choice == Choice::OneCall || client == Ingress::Chat {
                body["parallel_tool_calls"] = json!(choice == Choice::Allowed);
            }
        }
        (Lane::ResponsesApiKey | Lane::ResponsesChatgptOauth | Lane::ResponsesMantle, _) => {
            body["parallel_tool_calls"] = json!(choice == Choice::Allowed);
        }
    }
    body
}

#[tokio::test]
async fn each_provider_receives_the_client_choice_in_its_own_format() {
    let mut wrong = Vec::new();
    for lane in Lane::ALL {
        for client in CLIENTS {
            // Arrange
            let unstated = upstream_body(lane, client, Choice::Unstated).await;
            for choice in [Choice::OneCall, Choice::Allowed] {
                // Act
                let sent = upstream_body(lane, client, choice).await;

                // Assert
                let want = expected(lane, client, choice, &unstated);
                if serde_json::from_str::<Value>(&sent).expect("json body") != want {
                    wrong.push(format!(
                        "{client:?} -> {lane:?}, {choice:?}\n  sent {sent}\n  want {want}"
                    ));
                }
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "{} rows:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

#[tokio::test]
async fn a_request_without_the_setting_keeps_its_bytes_on_every_provider() {
    // Arrange / Act
    let mut bodies = BTreeMap::new();
    for lane in Lane::ALL {
        for client in CLIENTS {
            let body = upstream_body(lane, client, Choice::Unstated).await;
            bodies.insert(format!("{client:?} -> {lane:?}"), body);
        }
    }

    // Assert
    insta::assert_json_snapshot!("bodies_without_the_setting", bodies);
}

fn model_allowing_several_calls() -> routectl_router::ModelEntry {
    routectl_router::ModelEntry::new(PROVIDER, UPSTREAM)
        .with_payload_extras(json!({"parallel_tool_calls": true}))
}

#[tokio::test]
async fn a_model_payload_extra_replaces_the_client_choice() {
    for lane in [Lane::Chat, Lane::ResponsesApiKey] {
        for client in CLIENTS {
            // Arrange
            let mut probe = lane.case(client, request(client, Choice::OneCall));
            probe.model = model_allowing_several_calls;

            // Act
            let (_router, _client, sent) = serve_recording(&probe).await;

            // Assert
            let body: Value = serde_json::from_slice(&sent[0]).expect("json body");
            assert_eq!(body["parallel_tool_calls"], true, "{client:?} -> {lane:?}");
        }
    }
}
