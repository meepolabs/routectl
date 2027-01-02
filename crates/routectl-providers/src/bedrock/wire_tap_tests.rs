//! The bytes each Bedrock send site deposits on the attempt's wire tap are
//! exactly the bytes the upstream received, on both API shapes and on both
//! the complete and the stream path. A token count deposits the request body
//! its CountTokens envelope carries, decoded from that one wrapping.

use std::sync::{Arc, Mutex, PoisonError};

use aws_smithy_types::event_stream::{Header, HeaderValue, Message as FrameMessage};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use bytes::Bytes;
use futures::StreamExt;
use routectl_core::wire_check::WireTap;
use routectl_core::{ChatRequest, Provider};
use serde_json::json;
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate, matchers::method};

use super::{BedrockApiShape, BedrockConfig, BedrockCreds, BedrockProvider, auth};

#[derive(Clone, Copy, Debug)]
enum Call {
    Complete,
    Stream,
    Count,
}

struct Capture {
    shape: BedrockApiShape,
    call: Call,
    bodies: Arc<Mutex<Vec<Vec<u8>>>>,
}

impl Respond for Capture {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        self.bodies
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(request.body.clone());
        match (self.call, self.shape) {
            (Call::Complete, BedrockApiShape::Invoke) => {
                ResponseTemplate::new(200).set_body_json(json!({
                    "id": "msg_d", "type": "message", "role": "assistant",
                    "model": "anthropic.claude-opus-5-5",
                    "content": [{"type": "text", "text": "ok"}],
                    "stop_reason": "end_turn",
                    "usage": {"input_tokens": 3, "output_tokens": 1}
                }))
            }
            (Call::Complete, BedrockApiShape::Converse) => ResponseTemplate::new(200)
                .set_body_json(json!({
                    "output": {"message": {"role": "assistant", "content": [{"text": "ok"}]}},
                    "stopReason": "end_turn",
                    "usage": {"inputTokens": 3, "outputTokens": 1, "totalTokens": 4}
                })),
            (Call::Count, _) => ResponseTemplate::new(200).set_body_json(json!({"inputTokens": 7})),
            (Call::Stream, shape) => ResponseTemplate::new(200)
                .set_body_raw(stream_bytes(shape), "application/vnd.amazon.eventstream"),
        }
    }
}

fn frame(event_type: &str, payload: &str) -> Vec<u8> {
    let message = FrameMessage::new(Bytes::from(payload.to_string().into_bytes()))
        .add_header(Header::new(
            ":message-type",
            HeaderValue::String("event".to_string().into()),
        ))
        .add_header(Header::new(
            ":event-type",
            HeaderValue::String(event_type.to_string().into()),
        ));
    let mut buf = Vec::new();
    aws_smithy_eventstream::frame::write_message_to(&message, &mut buf).expect("encode frame");
    buf
}

fn stream_bytes(shape: BedrockApiShape) -> Vec<u8> {
    match shape {
        BedrockApiShape::Invoke => [
            r#"{"type":"message_start","message":{"id":"msg_d","type":"message","role":"assistant","content":[],"model":"anthropic.claude-opus-5-5","usage":{"input_tokens":3,"output_tokens":1}}}"#,
            r#"{"type":"message_stop"}"#,
        ]
        .iter()
        .flat_map(|event| {
            frame(
                "chunk",
                &json!({ "bytes": B64.encode(event.as_bytes()) }).to_string(),
            )
        })
        .collect(),
        BedrockApiShape::Converse => [
            ("messageStart", r#"{"role":"assistant"}"#),
            ("messageStop", r#"{"stopReason":"end_turn"}"#),
        ]
        .iter()
        .flat_map(|(event_type, payload)| frame(event_type, payload))
        .collect(),
    }
}

async fn lane(
    shape: BedrockApiShape,
    call: Call,
) -> (BedrockProvider, Arc<Mutex<Vec<Vec<u8>>>>, MockServer) {
    let server = MockServer::start().await;
    let bodies = Arc::new(Mutex::new(Vec::new()));
    Mock::given(method("POST"))
        .respond_with(Capture {
            shape,
            call,
            bodies: Arc::clone(&bodies),
        })
        .mount(&server)
        .await;
    let creds = BedrockCreds::BearerKey {
        key: "deposit-test-key".into(),
    };
    let cfg = BedrockConfig {
        id: "bedrock-deposit".into(),
        region: "us-east-1".into(),
        model_id: "us.anthropic.claude-opus-5-5".into(),
        api_shape: shape,
        creds: creds.clone(),
        user_agent: None,
        header_extras: Vec::new(),
    };
    let resolved = auth::resolve(&creds, "us-east-1").await.expect("resolve");
    let mut provider = BedrockProvider::new(cfg, resolved).expect("canonical region");
    provider.client =
        crate::http_client::build_no_redirect(None, &server.uri()).expect("loopback client");
    provider.runtime_origin = server.uri();
    (provider, bodies, server)
}

fn tapped_request() -> (ChatRequest, WireTap) {
    let tap = WireTap::default();
    let mut req = ChatRequest {
        model: "us.anthropic.claude-opus-5-5".into(),
        messages: vec![routectl_core::test_utils::user_msg("hello")].into(),
        max_tokens: Some(16),
        ..Default::default()
    };
    req.routectl_internal.wire_tap = Some(tap.clone());
    (req, tap)
}

async fn send(provider: &BedrockProvider, call: Call, req: ChatRequest) {
    match call {
        Call::Complete => drop(provider.complete(req).await.expect("completes")),
        Call::Stream => {
            let chunks: Vec<_> = provider.stream(req).await.expect("opens").collect().await;
            for chunk in chunks {
                chunk.expect("no stream error");
            }
        }
        Call::Count => drop(provider.count_tokens(req).await.expect("counts")),
    }
}

#[tokio::test]
async fn each_send_site_deposits_the_bytes_the_upstream_received() {
    for shape in [BedrockApiShape::Invoke, BedrockApiShape::Converse] {
        for call in [Call::Complete, Call::Stream] {
            let (provider, bodies, _server) = lane(shape, call).await;
            let (req, tap) = tapped_request();

            send(&provider, call, req).await;

            let wire = bodies
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            assert_eq!(wire.len(), 1, "{shape:?} {call:?}: one upstream call");
            let contents = tap.take_request();
            let deposited = contents
                .request()
                .expect("the send site deposited the body");
            assert_eq!(
                Some(deposited.as_ref()),
                wire.first().map(Vec::as_slice),
                "{shape:?} {call:?}: deposit differs from the transmitted body"
            );
        }
    }
}

/// The request body a CountTokens envelope carries, as bytes: Invoke's
/// base64-decoded `invokeModel.body`, Converse's `converse` object.
fn carried_body(shape: BedrockApiShape, envelope: &[u8]) -> Vec<u8> {
    let envelope: serde_json::Value = serde_json::from_slice(envelope).expect("JSON envelope");
    match shape {
        BedrockApiShape::Invoke => {
            let encoded = envelope["input"]["invokeModel"]["body"]
                .as_str()
                .expect("base64 invoke body");
            B64.decode(encoded).expect("valid base64")
        }
        BedrockApiShape::Converse => {
            serde_json::to_vec(&envelope["input"]["converse"]).expect("serialize converse")
        }
    }
}

#[tokio::test]
async fn count_tokens_deposits_the_body_its_envelope_carries() {
    for shape in [BedrockApiShape::Invoke, BedrockApiShape::Converse] {
        let (provider, bodies, _server) = lane(shape, Call::Count).await;
        let (req, tap) = tapped_request();

        send(&provider, Call::Count, req).await;

        let wire = bodies
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        assert_eq!(wire.len(), 1, "{shape:?}: one upstream call");
        let carried = carried_body(shape, &wire[0]);
        let contents = tap.take_request();
        let deposited = contents
            .request()
            .unwrap_or_else(|| panic!("{shape:?}: the count deposited the body it sent"));
        assert_eq!(
            deposited.as_ref(),
            carried.as_slice(),
            "{shape:?}: deposit differs from the body the envelope carries"
        );
        let carried: serde_json::Value = serde_json::from_slice(&carried).expect("JSON body");
        assert!(
            carried.get("messages").is_some(),
            "{shape:?}: the carried body is the request, not the envelope"
        );
    }
}

/// Count the tokens of one Invoke request and compare the traced line with
/// the bytes the upstream received.
fn assert_count_trace_gives_only_the_length() {
    const PROMPT: &str = "PLANTED-PROMPT-7c1e";
    const TOKEN: &str = "PLANTED-TOKEN-55ab";
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        let (provider, bodies, _server) = lane(BedrockApiShape::Invoke, Call::Count).await;
        let (mut req, _tap) = tapped_request();
        req.messages = vec![routectl_core::test_utils::user_msg(PROMPT)].into();
        req.tools = Some(vec![routectl_core::ToolDef::Other(serde_json::json!({
            "type": "web_search_20250305", "name": "web_search", "access_token": TOKEN}))]);

        let ((), events) = routectl_testkit::with_capture(send(&provider, Call::Count, req)).await;

        let wire = bodies
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let carried = carried_body(BedrockApiShape::Invoke, &wire[0]);
        let carried = String::from_utf8(carried).expect("JSON text");
        assert!(carried.contains(PROMPT), "control: {carried}");
        assert!(carried.contains(TOKEN), "control: {carried}");
        let envelope: serde_json::Value = serde_json::from_slice(&wire[0]).expect("envelope");
        let encoded = envelope["input"]["invokeModel"]["body"]
            .as_str()
            .expect("encoded body");
        let traced: Vec<_> = events
            .iter()
            .filter(|e| e.message == "outgoing request body")
            .filter_map(|e| e.field("body"))
            .collect();
        let expected = format!(
            r#"{{"input":{{"invokeModel":{{"body":"<redacted len={}>"}}}}}}"#,
            encoded.len()
        );
        assert_eq!(traced, [expected.as_str()]);
        let all = format!("{events:?}");
        for hidden in [PROMPT, TOKEN, encoded] {
            assert!(!all.contains(hidden), "{hidden}: {all}");
        }
    });
}

#[test]
fn invoke_count_trace_gives_a_length_with_prompt_redaction_on() {
    routectl_testkit::child_process::in_child(
        module_path!(),
        "invoke_count_trace_gives_a_length_with_prompt_redaction_on",
        &[("ROUTECTL_LOG_REDACT_PROMPTS", "1".to_owned())],
        |_| assert_count_trace_gives_only_the_length(),
    );
}

#[test]
fn invoke_count_trace_gives_a_length_with_prompt_redaction_off() {
    routectl_testkit::child_process::in_child(
        module_path!(),
        "invoke_count_trace_gives_a_length_with_prompt_redaction_off",
        &[],
        |_| assert_count_trace_gives_only_the_length(),
    );
}

/// One Converse request with every kind of block that names itself by its
/// member, as a client sends it.
fn converse_request_with_documents() -> ChatRequest {
    let (mut req, _tap) = tapped_request();
    req.temperature = Some(0.5);
    req.messages = serde_json::from_value::<Vec<routectl_core::Message>>(json!([
        {"role": "user", "content": [
            {"type": "text", "text": "PLANTED-TEXT"},
            {"type": "document", "title": "PLANTED-TITLE",
                "source": {"type": "text", "media_type": "text/plain", "data": "PLANTED-DATA"}},
            {"type": "document", "title": "PLANTED-CITED", "citations": {"enabled": true},
                "source": {"type": "text", "media_type": "text/plain", "data": "PLANTED-BODY"}},
            {"type": "image",
                "source": {"type": "base64", "media_type": "image/png", "data": "UExBTlRFRA=="}},
            {"type": "search_result", "title": "PLANTED-RESULT",
                "source": "https://example.com/kb", "citations": {"enabled": true},
                "content": [{"type": "text", "text": "PLANTED-FOUND"}]},
        ]},
        {"role": "assistant", "content": [
            {"type": "tool_use", "id": "toolu_1", "name": "lookup", "input": {"q": "PLANTED-ARG"}}]},
        {"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "toolu_1", "is_error": false, "content": [
                {"type": "document", "title": "PLANTED-ANSWER", "source": {
                    "type": "text", "media_type": "text/plain", "data": "PLANTED-OUTPUT"}}]}]},
        {"role": "assistant", "content": [
            {"type": "tool_use", "id": "toolu_2", "name": "lookup", "input": {"q": "PLANTED-NEXT"}}]},
        {"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "toolu_2", "content": [
                {"type": "search_result", "title": "PLANTED-HOURS",
                    "source": "https://example.com/hours", "citations": {"enabled": true},
                    "content": [{"type": "text", "text": "PLANTED-OPEN"},
                                {"type": "text", "text": "PLANTED-CLOSED"}]},
                {"type": "search_result", "title": "PLANTED-Caf\u{e9}",
                    "source": "https://example.com/menu", "citations": {"enabled": true},
                    "content": [{"type": "text", "text": "PLANTED-\u{6771}\u{4eac}"}]}]}]},
    ]))
    .expect("messages")
    .into();
    req.tools = Some(
        serde_json::from_value(json!([{"type": "function", "function": {"name": "lookup",
            "description": "find", "parameters": {"type": "object",
                "properties": {"document": {"type": "object", "title": "shown"}}}}}]))
        .expect("tools"),
    );
    req
}

/// The body the upstream received and the traced one, for each send site.
fn sent_and_traced_converse_bodies() -> Vec<(Call, serde_json::Value, String)> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    [Call::Complete, Call::Stream, Call::Count]
        .into_iter()
        .map(|call| {
            runtime.block_on(async {
                let (provider, bodies, _server) = lane(BedrockApiShape::Converse, call).await;
                let req = converse_request_with_documents();
                let ((), events) = routectl_testkit::with_capture(send(&provider, call, req)).await;
                let wire = bodies
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone();
                let traced: Vec<_> = events
                    .iter()
                    .filter(|e| e.message == "outgoing request body")
                    .filter_map(|e| e.field("body"))
                    .collect();
                assert_eq!(traced.len(), 1, "{call:?}: {events:?}");
                let sent = serde_json::from_slice(&wire[0]).expect("JSON body");
                (call, sent, traced[0].to_owned())
            })
        })
        .collect()
}

/// The converse part of a body or of the envelope of a token count.
fn converse_part(body: &serde_json::Value) -> &serde_json::Value {
    body.pointer("/input/converse").unwrap_or(body)
}

#[test]
fn converse_trace_hides_documents_and_search_results_with_prompt_redaction_on() {
    routectl_testkit::child_process::in_child(
        module_path!(),
        "converse_trace_hides_documents_and_search_results_with_prompt_redaction_on",
        &[("ROUTECTL_LOG_REDACT_PROMPTS", "1".to_owned())],
        |_| {
            for (call, sent, traced) in sent_and_traced_converse_bodies() {
                let traced: serde_json::Value = serde_json::from_str(&traced).expect("JSON line");
                let mut expected = converse_part(&sent).clone();
                let turn = "/messages/0/content";
                let found = "/messages/4/content/0/toolResult/content";
                for pointer in [
                    format!("{turn}/0/text"),
                    format!("{turn}/1/document/name"),
                    format!("{turn}/1/document/source/bytes"),
                    format!("{turn}/2/document/name"),
                    format!("{turn}/2/document/source/text"),
                    format!("{turn}/3/image/source/bytes"),
                    format!("{turn}/4/searchResult/title"),
                    format!("{turn}/4/searchResult/content/0/text"),
                    "/messages/2/content/0/toolResult/content/0/document/name".to_owned(),
                    "/messages/2/content/0/toolResult/content/0/document/source/bytes".to_owned(),
                    format!("{found}/0/searchResult/title"),
                    format!("{found}/0/searchResult/content/0/text"),
                    format!("{found}/0/searchResult/content/1/text"),
                    format!("{found}/1/searchResult/title"),
                    format!("{found}/1/searchResult/content/0/text"),
                ] {
                    let leaf = expected
                        .pointer_mut(&pointer)
                        .unwrap_or_else(|| panic!("{pointer}: {sent}"));
                    let len = leaf.as_str().expect("text leaf").chars().count();
                    *leaf = json!(format!("<redacted len={len}>"));
                }
                for pointer in [
                    format!("{turn}/2/document/citations"),
                    format!("{turn}/4/searchResult/citations"),
                    format!("{found}/0/searchResult/citations"),
                    format!("{found}/1/searchResult/citations"),
                    "/messages/1/content/0/toolUse/input".to_owned(),
                    "/messages/3/content/0/toolUse/input".to_owned(),
                ] {
                    *expected
                        .pointer_mut(&pointer)
                        .unwrap_or_else(|| panic!("{pointer}: {sent}")) = json!({"redacted": true});
                }
                assert_eq!(*converse_part(&traced), expected, "{call:?}");

                let shown = |pointer: &str| converse_part(&traced).pointer(pointer).cloned();
                for (pointer, value) in [
                    ("/messages/0/content/1/document/format", json!("txt")),
                    ("/messages/0/content/3/image/format", json!("png")),
                    (
                        "/messages/0/content/4/searchResult/source",
                        json!("https://example.com/kb"),
                    ),
                    ("/messages/1/content/0/toolUse/name", json!("lookup")),
                    ("/messages/1/content/0/toolUse/toolUseId", json!("toolu_1")),
                    ("/messages/2/content/0/toolResult/status", json!("success")),
                    (
                        "/messages/4/content/0/toolResult/content/0/searchResult/source",
                        json!("https://example.com/hours"),
                    ),
                    (
                        "/messages/4/content/0/toolResult/content/1/searchResult/source",
                        json!("https://example.com/menu"),
                    ),
                    (
                        "/toolConfig/tools/0/toolSpec/inputSchema/json/properties/document/title",
                        json!("shown"),
                    ),
                ] {
                    assert_eq!(shown(pointer), Some(value), "{call:?} {pointer}: {traced}");
                }
                if !matches!(call, Call::Count) {
                    assert_eq!(
                        shown("/inferenceConfig"),
                        Some(json!({"maxTokens": 16, "temperature": 0.5})),
                        "{call:?}: {traced}"
                    );
                }
            }
        },
    );
}

#[test]
fn converse_trace_gives_the_sent_body_with_prompt_redaction_off() {
    routectl_testkit::child_process::in_child(
        module_path!(),
        "converse_trace_gives_the_sent_body_with_prompt_redaction_off",
        &[],
        |_| {
            for (call, sent, traced) in sent_and_traced_converse_bodies() {
                assert!(traced.contains("PLANTED-TITLE"), "{call:?}: {traced}");
                assert_eq!(traced, sent.to_string(), "{call:?}");
            }
        },
    );
}

/// A client's search result goes out as the block Converse has for one, as a
/// message block and in either form a tool result arrives in, whole, streamed
/// and counted.
#[tokio::test]
async fn a_search_result_reaches_converse_as_its_own_block_on_every_call() {
    let found = json!({"type": "search_result", "source": "https://example.com/a",
        "title": "Caf\u{e9} hours", "citations": {"enabled": true},
        "content": [{"type": "text", "text": "Open daily."}, {"type": "text", "text": "\u{6771}"}]});
    let want = json!({"searchResult": {"source": "https://example.com/a",
        "title": "Caf\u{e9} hours", "citations": {"enabled": true},
        "content": [{"text": "Open daily."}, {"text": "\u{6771}"}]}});
    let ask = json!({"role": "user", "content": "hi"});
    let call = json!({"role": "assistant", "content": [
        {"type": "tool_use", "id": "t1", "name": "look", "input": {}}]});
    let answer = |content: serde_json::Value| {
        json!({"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "t1", "content": content}]})
    };
    let in_result = "/messages/2/content/0/toolResult/content/0";
    let rows = [
        (
            "message block",
            json!([{"role": "user", "content": [found]}]),
            "/messages/0/content/0",
        ),
        (
            "raw tool result list",
            json!([ask, call, answer(json!([found]))]),
            in_result,
        ),
        (
            "raw tool result object",
            json!([ask, call, answer(found.clone())]),
            in_result,
        ),
        (
            "tool message of parts",
            json!([ask, call, {"role": "tool", "tool_call_id": "t1", "content": [found]}]),
            in_result,
        ),
    ];
    let mut wrong = Vec::new();
    for (name, messages, at) in rows {
        for call in [Call::Complete, Call::Stream, Call::Count] {
            let (provider, bodies, _server) = lane(BedrockApiShape::Converse, call).await;
            let (mut req, _tap) = tapped_request();
            req.messages = serde_json::from_value::<Vec<routectl_core::Message>>(messages.clone())
                .expect("messages parse")
                .into();

            send(&provider, call, req).await;

            let wire = bodies
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            let body: serde_json::Value = match call {
                Call::Count => {
                    serde_json::from_slice(&carried_body(BedrockApiShape::Converse, &wire[0]))
                }
                Call::Complete | Call::Stream => serde_json::from_slice(&wire[0]),
            }
            .expect("JSON body");
            if body.pointer(at) != Some(&want) {
                wrong.push(format!("{name}, {call:?}: {}", body["messages"]));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
