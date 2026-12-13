//! The stream parser keeps the reply members the canonical chunk has no
//! slot for exactly when the client speaks the Anthropic dialect, on the
//! direct API and on Bedrock's managed surface alike.

use routectl_core::{ChatChunk, ChatRequest, OpaqueSseEvent, Provider, RequestProvenance};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;

const STREAM_BODY: &str = concat!(
    "event: message_start\n",
    "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_c\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"claude-x\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{\"input_tokens\":3,\"output_tokens\":0,\"service_tier\":\"priority\",\"speed\":\"fast\",\"inference_geo\":\"us\"},\"container\":{\"id\":\"cntr_1\"},\"context_management\":{\"applied_edits\":[]},\"input_transformations\":[]}}\n\n",
    "event: message_delta\n",
    "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\",\"stop_sequence\":null,\"stop_details\":{\"type\":\"d\"}},\"safeguard_results\":[],\"usage\":{\"output_tokens\":1,\"service_tier\":\"standard\",\"output_tokens_details\":{\"thinking_tokens\":0}}}\n\n",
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

/// Each carried member set as (event type, member names), in stream
/// order, and the closing usage's carried member names.
fn carried(chunks: &[ChatChunk]) -> (Vec<(String, Vec<String>)>, Vec<String>) {
    let events = chunks
        .iter()
        .flat_map(|c| c.opaque_events.iter())
        .filter_map(|event| match event {
            OpaqueSseEvent::KnownEventExtras {
                event_type,
                members,
                ..
            } => Some((event_type.clone(), members.keys().cloned().collect())),
            _ => None,
        })
        .collect();
    let usage = chunks
        .iter()
        .filter_map(|c| c.usage.as_ref())
        .flat_map(|u| u.extras.keys().cloned())
        .collect();
    (events, usage)
}

/// The `stop_details` the closing `message_delta` carried in its delta.
fn carried_stop_details(chunks: &[ChatChunk]) -> Option<serde_json::Value> {
    chunks
        .iter()
        .flat_map(|c| c.opaque_events.iter())
        .find_map(|event| match event {
            OpaqueSseEvent::KnownEventExtras {
                event_type,
                members,
                ..
            } if event_type == "message_delta" => {
                members.get("delta")?.get("stop_details").cloned()
            }
            _ => None,
        })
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

        // Assert
        let names = |list: &[&str]| -> Vec<String> { list.iter().map(|n| (*n).into()).collect() };
        let want = if expected {
            (
                vec![
                    (
                        "message_start".into(),
                        names(&[
                            "container",
                            "context_management",
                            "input_transformations",
                            "usage",
                        ]),
                    ),
                    (
                        "message_delta".into(),
                        names(&["delta", "safeguard_results"]),
                    ),
                ],
                names(&["output_tokens_details", "service_tier"]),
            )
        } else {
            (Vec::new(), Vec::new())
        };
        assert_eq!(carried(&chunks), want, "{lane} {provenance:?}");
        assert_eq!(
            carried_stop_details(&chunks),
            expected.then(|| serde_json::json!({"type": "d"})),
            "{lane} {provenance:?}"
        );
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
