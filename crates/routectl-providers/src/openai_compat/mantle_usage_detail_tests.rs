//! On the Bedrock mantle lane, as on a first-party host, the usage detail
//! members the upstream sent ride the canonical usage whole, stamped as
//! Chat so only a Chat render emits them, beside the typed counts lifted
//! from them; on the complete and the streaming path.

use futures::StreamExt;
use routectl_core::wire_check::IngressDialect;
use routectl_core::{ChatRequest, Provider, RequestProvenance};
use serde_json::{Map, Value, json};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::{OpenAiCompatConfig, OpenAiCompatProvider};
use crate::bedrock::auth::ResolvedCreds;
use crate::mantle::MantleAuth;

fn detail_usage() -> Value {
    json!({"prompt_tokens": 100, "completion_tokens": 20, "total_tokens": 120,
           "prompt_cache_hit_tokens": 60, "prompt_cache_miss_tokens": 40,
           "prompt_tokens_details": {"cached_tokens": 60, "audio_tokens": 3,
                                     "video_tokens": 5},
           "completion_tokens_details": {"reasoning_tokens": 7}})
}

const DETAIL_MEMBERS: [&str; 4] = [
    "prompt_cache_hit_tokens",
    "prompt_cache_miss_tokens",
    "prompt_tokens_details",
    "completion_tokens_details",
];

async fn mantle_origin(stream: bool) -> MockServer {
    let server = MockServer::start().await;
    let reply = if stream {
        let frames = [
            json!({"id": "c", "object": "chat.completion.chunk", "model": "m",
                   "choices": [{"index": 0, "delta": {"role": "assistant", "content": "ok"},
                                "finish_reason": "stop"}]}),
            json!({"id": "c", "object": "chat.completion.chunk", "model": "m",
                   "choices": [], "usage": detail_usage()}),
        ];
        let body: String = frames
            .iter()
            .map(|f| format!("data: {f}\n\n"))
            .chain(std::iter::once("data: [DONE]\n\n".to_string()))
            .collect();
        ResponseTemplate::new(200)
            .set_body_string(body)
            .append_header("content-type", "text/event-stream")
    } else {
        ResponseTemplate::new(200).set_body_json(json!({
            "id": "c", "object": "chat.completion", "model": "m",
            "choices": [{"index": 0, "finish_reason": "stop",
                         "message": {"role": "assistant", "content": "ok"}}],
            "usage": detail_usage()}))
    };
    Mock::given(method("POST"))
        .respond_with(reply)
        .mount(&server)
        .await;
    server
}

fn mantle_provider(server: &MockServer) -> OpenAiCompatProvider {
    OpenAiCompatProvider::new(OpenAiCompatConfig {
        mantle: Some(MantleAuth {
            region: "us-west-2".into(),
            creds: ResolvedCreds::Bearer {
                key: "mantle-usage-key".into(),
            },
        }),
        ..OpenAiCompatConfig::new("mantle-usage", format!("{}/openai/v1", server.uri()), "")
    })
}

fn chat_request(stream: bool) -> ChatRequest {
    let mut req: ChatRequest = serde_json::from_value(json!({
        "model": "openai.gpt-oss-120b",
        "messages": [{"role": "user", "content": "hi"}],
        "stream": stream,
    }))
    .expect("fixture is a canonical request");
    req.routectl_internal.provenance = RequestProvenance::OpenaiIngress;
    req
}

/// The usage members carried, the Chat stamp, and the lifted counts
/// `(reasoning, cache read)`, from the complete or the streamed answer.
async fn usage_seen(stream: bool) -> (Map<String, Value>, bool, (Option<u32>, Option<u32>)) {
    let server = mantle_origin(stream).await;
    let provider = mantle_provider(&server);
    if !stream {
        let resp = provider
            .complete(chat_request(false))
            .await
            .expect("completes");
        let usage = resp.usage.expect("usage");
        let stamped = resp.upstream_meta.and_then(|m| m.wire_dialect) == Some(IngressDialect::Chat);
        return (
            usage.extras,
            stamped,
            (usage.reasoning_tokens, usage.cache_read_input_tokens),
        );
    }
    let chunks: Vec<_> = provider
        .stream(chat_request(true))
        .await
        .expect("stream opens")
        .map(|c| c.expect("no stream error"))
        .collect()
        .await;
    let usage_chunk = chunks
        .into_iter()
        .find(|c| c.usage.is_some())
        .expect("usage chunk");
    let stamped =
        usage_chunk.upstream_meta.and_then(|m| m.wire_dialect) == Some(IngressDialect::Chat);
    let usage = usage_chunk.usage.expect("usage");
    (
        usage.extras,
        stamped,
        (usage.reasoning_tokens, usage.cache_read_input_tokens),
    )
}

#[tokio::test]
async fn the_mantle_lane_keeps_usage_detail_members_as_sent() {
    for stream in [false, true] {
        // Act
        let (carried, stamped, lifted) = usage_seen(stream).await;

        // Assert
        let sent = detail_usage();
        for member in DETAIL_MEMBERS {
            assert_eq!(
                carried.get(member),
                Some(&sent[member]),
                "stream={stream}: {member}"
            );
        }
        assert!(stamped, "stream={stream}: stamped as Chat");
        assert_eq!(lifted, (Some(7), Some(60)), "stream={stream}: typed lifts");
    }
}
