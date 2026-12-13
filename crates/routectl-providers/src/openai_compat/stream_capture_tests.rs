//! The Chat stream keeps the chunk, choice and usage members canonical does
//! not model exactly when the client speaks Chat Completions, on the direct
//! wire and on Bedrock's managed surface alike.

use futures::StreamExt;
use routectl_core::{ChatChunk, ChatRequest, Provider, RequestProvenance};
use serde_json::json;
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::{OpenAiCompatConfig, OpenAiCompatProvider};

async fn upstream() -> MockServer {
    let server = MockServer::start().await;
    let frames = [
        json!({"id": "c", "object": "chat.completion.chunk", "model": "m",
               "provider": "OpenAI", "obfuscation": "a1",
               "choices": [{"index": 0, "delta": {"role": "assistant", "content": "ok"},
                            "finish_reason": "stop", "native_finish_reason": "completed"}]}),
        json!({"id": "c", "object": "chat.completion.chunk", "model": "m", "choices": [],
               "usage": {"prompt_tokens": 3, "completion_tokens": 1, "total_tokens": 4,
                         "cost": 0.5}}),
    ];
    let body: String = frames
        .iter()
        .map(|f| format!("data: {f}\n\n"))
        .chain(std::iter::once("data: [DONE]\n\n".to_string()))
        .collect();
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(body)
                .append_header("content-type", "text/event-stream"),
        )
        .mount(&server)
        .await;
    server
}

fn direct_provider(server: &MockServer) -> OpenAiCompatProvider {
    OpenAiCompatProvider::new(OpenAiCompatConfig::new(
        "capture-test",
        server.uri(),
        "api-key-fixture",
    ))
}

#[cfg(feature = "bedrock")]
fn mantle_provider(server: &MockServer) -> OpenAiCompatProvider {
    OpenAiCompatProvider::new(OpenAiCompatConfig {
        mantle: Some(crate::mantle::MantleAuth {
            region: "us-west-2".into(),
            creds: crate::bedrock::auth::ResolvedCreds::Bearer {
                key: "mantle-key-fixture".into(),
            },
        }),
        ..OpenAiCompatConfig::new("capture-test", format!("{}/openai/v1", server.uri()), "")
    })
}

async fn streamed(
    provider: &OpenAiCompatProvider,
    provenance: RequestProvenance,
) -> Vec<ChatChunk> {
    let mut req: ChatRequest = serde_json::from_value(json!({
        "model": "m", "messages": [{"role": "user", "content": "hi"}], "stream": true,
    }))
    .expect("fixture is a canonical request");
    req.routectl_internal.provenance = provenance;
    provider
        .stream(req)
        .await
        .expect("stream opens")
        .map(|item| item.expect("no stream error"))
        .collect()
        .await
}

/// What the stream carried: the chunk members, the choice-0 members, and
/// the usage members, each by name.
fn carried(chunks: &[ChatChunk]) -> (Vec<String>, Vec<String>, Vec<String>) {
    let envelopes: Vec<_> = chunks
        .iter()
        .filter_map(|c| c.upstream_meta.as_ref()?.openai_chat.clone())
        .collect();
    let members = envelopes
        .iter()
        .flat_map(|e| e.members.keys().cloned())
        .collect();
    let choice = envelopes
        .iter()
        .filter_map(|e| e.choice_members.get(&0))
        .flat_map(|m| m.keys().cloned())
        .collect();
    let usage = chunks
        .iter()
        .filter_map(|c| c.usage.as_ref())
        .flat_map(|u| u.extras.keys().cloned())
        .collect();
    (members, choice, usage)
}

async fn assert_captures_only_for_a_chat_client(lane: &str, provider: &OpenAiCompatProvider) {
    let rows = [
        (RequestProvenance::Library, false),
        (RequestProvenance::AnthropicIngress, false),
        (RequestProvenance::ResponsesIngress, false),
        (RequestProvenance::OpenaiIngress, true),
    ];
    for (provenance, expected) in rows {
        // Act
        let chunks = streamed(provider, provenance).await;

        // Assert
        let text: String = chunks
            .iter()
            .filter_map(|c| c.choices.first()?.delta.content.clone())
            .collect();
        assert_eq!(text, "ok", "{lane} {provenance:?}");
        let want = |names: &[&str]| -> Vec<String> {
            if expected {
                names.iter().map(|n| (*n).to_owned()).collect()
            } else {
                Vec::new()
            }
        };
        assert_eq!(
            carried(&chunks),
            (
                want(&["obfuscation", "provider"]),
                want(&["native_finish_reason"]),
                want(&["cost"])
            ),
            "{lane} {provenance:?}"
        );
    }
}

#[tokio::test]
async fn the_direct_stream_keeps_chat_members_only_for_a_chat_client() {
    let server = upstream().await;
    assert_captures_only_for_a_chat_client("direct", &direct_provider(&server)).await;
}

#[cfg(feature = "bedrock")]
#[tokio::test]
async fn the_mantle_stream_keeps_chat_members_only_for_a_chat_client() {
    let server = upstream().await;
    assert_captures_only_for_a_chat_client("mantle", &mantle_provider(&server)).await;
}
