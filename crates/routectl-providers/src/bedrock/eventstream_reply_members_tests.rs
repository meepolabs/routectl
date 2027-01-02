//! An Invoke stream keeps the reply members the canonical chunk has no
//! slot for when its caller asks for them, on the same chunks the direct
//! Anthropic stream carries them, and keeps none otherwise.

use super::*;
use aws_smithy_types::event_stream::{Header, HeaderValue};
use futures::stream::StreamExt;
use routectl_core::OpaqueSseEvent;

fn invoke_chunk(inner_event: &str) -> Vec<u8> {
    let b64 = B64_STANDARD.encode(inner_event.as_bytes());
    let frame = Message::new(Bytes::from(format!(r#"{{"bytes":"{b64}"}}"#).into_bytes()))
        .add_header(Header::new(
            ":message-type",
            HeaderValue::String("event".to_string().into()),
        ))
        .add_header(Header::new(
            ":event-type",
            HeaderValue::String("chunk".to_string().into()),
        ));
    let mut buf = Vec::new();
    aws_smithy_eventstream::frame::write_message_to(&frame, &mut buf)
        .expect("encode eventstream frame");
    buf
}

const EVENTS: [&str; 3] = [
    r#"{"type":"message_start","message":{"id":"m","type":"message","role":"assistant","content":[],"model":"x","usage":{"input_tokens":7,"output_tokens":0},"container":{"id":"cntr_1"},"input_transformations":[]}}"#,
    r#"{"type":"message_delta","delta":{"stop_reason":"end_turn","stop_sequence":null,"stop_details":{"type":"d"}},"safeguard_results":[],"usage":{"output_tokens":1,"service_tier":"standard","output_tokens_details":{"thinking_tokens":0}}}"#,
    r#"{"type":"message_stop"}"#,
];

async fn decode(captures_unknowns: bool) -> Vec<ChatChunk> {
    let wire: Vec<u8> = EVENTS.iter().flat_map(|e| invoke_chunk(e)).collect();
    let endpoint = reqwest::Url::parse("https://bedrock-runtime.us-east-1.amazonaws.com").unwrap();
    response_stream(
        BedrockApiShape::Invoke,
        "bedrock:members".into(),
        "us-east-1",
        &endpoint,
        futures::stream::iter(vec![Ok(Bytes::from(wire))]),
        captures_unknowns,
        false,
        None,
        None,
    )
    .map(|c| c.expect("no stream error"))
    .collect()
    .await
}

/// Each carried member set as (event type, member names), and the closing
/// usage's carried member names.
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

#[tokio::test]
async fn an_invoke_stream_carries_reply_members_only_when_asked() {
    // (row, capture flag, expected carried events, expected usage members)
    let carrying: (Vec<(String, Vec<String>)>, Vec<String>) = (
        vec![
            (
                "message_start".into(),
                vec!["container".into(), "input_transformations".into()],
            ),
            (
                "message_delta".into(),
                vec!["delta".into(), "safeguard_results".into()],
            ),
        ],
        vec!["output_tokens_details".into(), "service_tier".into()],
    );
    let rows = [
        ("capturing", true, carrying),
        ("not capturing", false, (Vec::new(), Vec::new())),
    ];
    for (row, captures, expected) in rows {
        // Act
        let chunks = decode(captures).await;

        // Assert
        assert_eq!(carried(&chunks), expected, "{row}");
        let usage = chunks
            .iter()
            .find_map(|c| c.usage.as_ref())
            .expect("closing usage");
        assert_eq!(usage.completion_tokens, Some(1), "{row}");
        assert_eq!(usage.reasoning_tokens, Some(0), "{row}: typed lift kept");
    }
}

#[tokio::test]
async fn the_public_invoke_stream_carries_no_reply_members() {
    // Arrange
    let wire: Vec<u8> = EVENTS.iter().flat_map(|e| invoke_chunk(e)).collect();

    // Act
    let chunks: Vec<ChatChunk> = invoke_stream(
        "bedrock:public".into(),
        futures::stream::iter(vec![Ok(Bytes::from(wire))]),
    )
    .map(|c| c.expect("no stream error"))
    .collect()
    .await;

    // Assert
    assert_eq!(carried(&chunks), (Vec::new(), Vec::new()));
}
