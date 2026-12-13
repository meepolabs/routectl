//! The stream parser keeps the reply members the canonical chunk has no
//! slot for exactly when the client speaks the Anthropic dialect, on the
//! direct API and on Bedrock's managed surface alike.

use routectl_core::{ChatChunk, ChatRequest, OpaqueSseEvent, Provider, RequestProvenance};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;

const STREAM_BODY: &str = concat!(
    "event: message_start\n",
    "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_c\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"claude-x\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{\"input_tokens\":3,\"output_tokens\":0,\"service_tier\":\"priority\",\"speed\":\"fast\",\"inference_geo\":\"us\"},\"container\":{\"id\":\"cntr_1\"}}}\n\n",
    "event: message_delta\n",
    "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\",\"stop_sequence\":null},\"safeguard_results\":[],\"usage\":{\"output_tokens\":1,\"service_tier\":\"standard\"}}\n\n",
    "event: message_stop\n",
    "data: {\"type\":\"message_stop\"}\n\n",
);

async fn upstream() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(STREAM_BODY)
                .append_header("content-type", "text/event-stream"),
        )
        .mount(&server)
        .await;
    server
}

fn loopback(mut provider: AnthropicApiProvider) -> AnthropicApiProvider {
    provider.client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()
        .expect("loopback client");
    provider
}

fn direct_provider(server: &MockServer) -> AnthropicApiProvider {
    let mut cfg = AnthropicApiConfig::new("capture-test", "api-key-fixture");
    cfg.base_url = server.uri();
    loopback(AnthropicApiProvider::new(cfg))
}

#[cfg(feature = "bedrock")]
async fn mantle_provider(server: &MockServer) -> AnthropicApiProvider {
    let creds = crate::bedrock::auth::resolve(
        &crate::bedrock::BedrockCreds::BearerKey {
            key: "mantle-key-fixture".into(),
        },
        "us-west-2",
    )
    .await
    .expect("bearer creds resolve");
    let mut cfg = AnthropicApiConfig::new("capture-test", "");
    cfg.base_url = server.uri();
    cfg.mantle = Some(MantleAuth {
        region: "us-west-2".into(),
        creds,
    });
    loopback(AnthropicApiProvider::new(cfg))
}

async fn streamed(
    provider: &AnthropicApiProvider,
    provenance: RequestProvenance,
) -> Vec<ChatChunk> {
    let mut req = ChatRequest {
        model: "claude-x".into(),
        max_tokens: Some(16),
        stream: Some(true),
        ..Default::default()
    };
    req.routectl_internal.provenance = provenance;
    let stream = provider.stream(req).await.expect("stream opens");
    futures::StreamExt::collect::<Vec<_>>(stream)
        .await
        .into_iter()
        .map(|item| item.expect("no stream error"))
        .collect()
}

/// The `usage` members carried on the stream's `message_start`, if any.
fn opening_usage_members(chunks: &[ChatChunk]) -> Option<serde_json::Value> {
    chunks
        .iter()
        .flat_map(|c| c.opaque_events.iter())
        .find_map(|event| match event {
            OpaqueSseEvent::KnownEventExtras {
                event_type,
                members,
                ..
            } if event_type == "message_start" => members.get("usage").cloned(),
            _ => None,
        })
}

/// The carried top-level member names, in stream order, and whether the
/// closing usage carried its own member.
fn carried(chunks: &[ChatChunk]) -> (Vec<String>, bool) {
    let names = chunks
        .iter()
        .flat_map(|c| c.opaque_events.iter())
        .filter_map(|event| match event {
            OpaqueSseEvent::KnownEventExtras { members, .. } => Some(members.keys().cloned()),
            _ => None,
        })
        .flatten()
        .collect();
    let usage_member = chunks
        .iter()
        .filter_map(|c| c.usage.as_ref())
        .any(|u| u.extras.contains_key("service_tier"));
    (names, usage_member)
}

async fn assert_captures_only_for_an_anthropic_client(lane: &str, provider: &AnthropicApiProvider) {
    let rows = [
        (RequestProvenance::Library, false),
        (RequestProvenance::OpenaiIngress, false),
        (RequestProvenance::ResponsesIngress, false),
        (RequestProvenance::AnthropicIngress, true),
    ];
    for (provenance, expected) in rows {
        // Act
        let chunks = streamed(provider, provenance).await;
        let (names, usage_member) = carried(&chunks);

        // Assert
        let want: Vec<String> = if expected {
            vec![
                "container".into(),
                "usage".into(),
                "safeguard_results".into(),
            ]
        } else {
            Vec::new()
        };
        assert_eq!(names, want, "{lane} {provenance:?}");
        assert_eq!(usage_member, expected, "{lane} {provenance:?}");
        let want_opening = expected.then(|| {
            serde_json::json!({"service_tier": "priority", "speed": "fast", "inference_geo": "us"})
        });
        assert_eq!(
            opening_usage_members(&chunks),
            want_opening,
            "{lane} {provenance:?}"
        );
    }
}

#[tokio::test]
async fn the_direct_stream_keeps_reply_members_only_for_an_anthropic_client() {
    let server = upstream().await;
    assert_captures_only_for_an_anthropic_client("direct", &direct_provider(&server)).await;
}

#[cfg(feature = "bedrock")]
#[tokio::test]
async fn the_mantle_stream_keeps_reply_members_only_for_an_anthropic_client() {
    let server = upstream().await;
    assert_captures_only_for_an_anthropic_client("mantle", &mantle_provider(&server).await).await;
}
