//! A Responses client served by a Claude lane gets the reply's thinking as
//! `reasoning` items, and echoing them back next turn round-trips safely:
//! an Anthropic upstream receives the original thinking block with its
//! signature, and a Responses upstream never receives the item as its own
//! reasoning.
//!
//! Both turns run the real adapters: the first reply renders through
//! `ResponsesIngress::render_response`, the client echoes its `output[]`
//! into the second request's `input[]`, and that request is parsed by
//! `ResponsesIngress::parse_request` and built by each egress.

use std::path::Path;
use std::sync::Arc;

use axum::http::HeaderMap;
use routectl_cli::ingress::openai_responses::ResponsesIngress;
use routectl_cli::ingress::{IngressAdapter, StreamRequestContext};
use routectl_core::{
    ChatChunk, ChatResponse, Choice, ChunkChoice, ChunkDelta, Message, MessageContent, Provider,
    ReasoningDetail, ReasoningDetailKind, Role,
};
use routectl_providers::anthropic_api::{
    AnthropicApiConfig, AnthropicApiProvider, AuthKind as AnthropicAuthKind, CloakConfig,
};
use routectl_providers::openai_responses::{
    AuthKind as ResponsesAuthKind, OpenAiResponsesConfig, OpenAiResponsesProvider,
};
use serde_json::{Value, json};

mod common;

const SIGNATURE: &str = "EqQBCkYIBxgCKkDmarker-signature";
const THINKING: &str = "multiply the tens then the ones";

fn anthropic_provider() -> AnthropicApiProvider {
    AnthropicApiProvider::new(AnthropicApiConfig {
        id: "anthropic-test".into(),
        auth: Arc::new(routectl_core::StaticToken::new("test-key")),
        base_url: "https://example.invalid".into(),
        anthropic_version: "2023-06-01".into(),
        auth_kind: AnthropicAuthKind::ApiKey,
        header_extras: Vec::new(),
        user_agent: None,
        forward_client_headers: Vec::new(),
        context_management: false,
        session_id: None,
        cloak: CloakConfig::default(),
        use_forwarded_bearer: false,
        client_identity: false,
        mantle: None,
    })
}

/// A provider on `auth_kind` whose cookie jar is `cookie_jar` in place of
/// the default resolution (`ROUTECTL_COOKIE_FILE`, then the config folder),
/// never saved.
fn responses_provider(auth_kind: ResponsesAuthKind, cookie_jar: &Path) -> OpenAiResponsesProvider {
    let mut cfg = OpenAiResponsesConfig::new("openai-responses:test", "test-key");
    cfg.base_url = "https://example.invalid/v1".into();
    cfg.auth_kind = auth_kind;
    cfg.persist_cookie_jar = false;
    OpenAiResponsesProvider::new_with_cookie_path_for_tests(cfg, cookie_jar.to_path_buf())
}

fn claude_detail(
    kind: ReasoningDetailKind,
    id: &str,
    index: u32,
    payload: Value,
) -> ReasoningDetail {
    ReasoningDetail {
        kind,
        id: Some(id.into()),
        format: Some("anthropic-claude-v1".into()),
        index: Some(index),
        payload,
    }
}

/// A Claude lane's reply, as the Anthropic egress hands it to the ingress.
fn claude_reply(details: Vec<ReasoningDetail>) -> ChatResponse {
    ChatResponse {
        id: "msg_01".into(),
        model: "claude-sonnet-4-5".into(),
        choices: vec![Choice {
            index: 0,
            message: Message {
                role: Role::Assistant,
                content: MessageContent::Text("442".into()),
                reasoning: None,
                reasoning_details: details,
                name: None,
                tool_call_id: None,
                tool_calls: None,
                refusal: None,
                extras: serde_json::Map::new(),
            },
            finish_reason: Some("stop".into()),
            matched_stop_sequence: None,
            logprobs: None,
        }],
        ..ChatResponse::default()
    }
}

fn signed_thinking() -> ReasoningDetail {
    claude_detail(
        ReasoningDetailKind::Text,
        "th_1",
        0,
        json!({"text": THINKING, "signature": SIGNATURE}),
    )
}

/// The first reply's `output[]` as a Responses client receives it.
fn served_output(reply: ChatResponse) -> Vec<Value> {
    let bytes = ResponsesIngress
        .render_response(reply)
        .expect("render reply");
    let body: Value = serde_json::from_slice(&bytes).expect("reply is JSON");
    body["output"].as_array().expect("output array").clone()
}

/// The second request, echoing `output` between the two user turns, parsed
/// by the Responses ingress.
fn second_turn(output: Vec<Value>) -> routectl_core::ChatRequest {
    let mut input = vec![json!({"role": "user", "content": "what is 17 * 26?"})];
    input.extend(output);
    input.push(json!({"role": "user", "content": "and doubled?"}));
    let body = json!({"model": "m", "input": input});
    let bytes = serde_json::to_vec(&body).expect("body serializes");
    ResponsesIngress
        .parse_request(&HeaderMap::new(), &bytes)
        .expect("second turn parses")
}

/// Every block of the assistant turn the Anthropic upstream receives.
fn anthropic_assistant_blocks(req: &routectl_core::ChatRequest) -> Vec<Value> {
    let sent = anthropic_provider()
        .normalize_request(req)
        .expect("anthropic normalize");
    let assistant: Vec<&Value> = sent["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .filter(|m| m["role"] == "assistant")
        .collect();
    assert_eq!(assistant.len(), 1, "{sent}");
    assistant[0]["content"].as_array().expect("blocks").clone()
}

#[test]
fn an_echoed_claude_reasoning_item_reaches_an_anthropic_upstream_as_its_thinking_block() {
    // Arrange
    let output = served_output(claude_reply(vec![signed_thinking()]));
    assert_eq!(output[0]["type"], "reasoning", "{output:?}");

    // Act
    let blocks = anthropic_assistant_blocks(&second_turn(output));

    // Assert
    assert_eq!(
        blocks[0],
        json!({"type": "thinking", "thinking": THINKING, "signature": SIGNATURE})
    );
    assert_eq!(blocks[1]["type"], "text");
    assert_eq!(blocks.len(), 2, "{blocks:?}");
}

#[test]
fn an_echoed_claude_reasoning_item_never_reaches_a_responses_upstream() {
    // Arrange
    let output = served_output(claude_reply(vec![signed_thinking()]));
    assert_eq!(output[0]["type"], "reasoning", "{output:?}");
    let req = second_turn(output);

    for lane in [
        ResponsesAuthKind::ApiKey,
        ResponsesAuthKind::BedrockMantle,
        ResponsesAuthKind::ChatgptOauth,
    ] {
        // Act
        let scratch = tempfile::tempdir().expect("cookie scratch");
        let sent = responses_provider(lane, &scratch.path().join("chatgpt.json"))
            .normalize_request(&req)
            .expect("responses normalize");

        // Assert
        let reasoning = sent["input"]
            .as_array()
            .expect("input")
            .iter()
            .filter(|item| item["type"] == "reasoning")
            .count();
        assert_eq!(reasoning, 0, "{lane:?}: {sent}");
        let wire = sent.to_string();
        assert!(!wire.contains(SIGNATURE), "{lane:?}: {wire}");
        assert!(!wire.contains(THINKING), "{lane:?}: {wire}");
        assert!(wire.contains("and doubled?"), "{lane:?}: {wire}");
    }
}

#[test]
fn a_reply_with_redacted_thinking_serves_no_claude_reasoning_to_replay() {
    // Arrange
    let reply = claude_reply(vec![
        signed_thinking(),
        claude_detail(
            ReasoningDetailKind::Encrypted,
            "th_2",
            1,
            json!({"data": "opaque-redacted"}),
        ),
    ]);

    // Act
    let output = served_output(reply);
    let blocks = anthropic_assistant_blocks(&second_turn(output.clone()));

    // Assert
    assert!(
        output.iter().all(|item| item["type"] != "reasoning"),
        "{output:?}"
    );
    assert!(
        blocks.iter().all(|b| b["type"] == "text"),
        "replay is all or nothing: {blocks:?}"
    );
}

/// Every undeclared wire-check finding of the client's second turn on a
/// Responses lane: the client body against the body sent, with the
/// ingress and egress declarations merged as the router merges them.
fn undeclared_findings(client: &Value, lane: ResponsesAuthKind) -> Vec<String> {
    use routectl_core::wire_check::{LaneClass, Leg, WireTap, diff};
    let bytes = serde_json::to_vec(client).expect("client body serializes");
    let mut req = ResponsesIngress
        .parse_request(&HeaderMap::new(), &bytes)
        .expect("responses ingress parse");
    let tap = WireTap::admitted();
    req.routectl_internal.wire_tap = Some(tap.clone());
    let scratch = tempfile::tempdir().expect("cookie scratch");
    let mut sent = responses_provider(lane, &scratch.path().join("chatgpt.json"))
        .normalize_request(&req)
        .expect("responses egress normalize");
    // The body is built non-streaming; the send then sets `stream` to the
    // mode it runs in, the client's here.
    sent["stream"] = client["stream"].clone();
    let contents = tap.take_request();
    let edits: Vec<_> = req
        .routectl_internal
        .declared_edits
        .iter()
        .chain(contents.edits(Leg::Request))
        .cloned()
        .collect();
    diff(client, &sent, LaneClass::Fidelity, &edits)
        .findings
        .iter()
        .map(|f| format!("{} {}", f.class.label(), f.path.as_str()))
        .collect()
}

#[test]
fn the_echoed_claude_item_a_responses_lane_drops_is_a_declared_edit() {
    // Arrange
    let output = served_output(claude_reply(vec![signed_thinking()]));
    assert_eq!(output[0]["type"], "reasoning", "{output:?}");
    let mut input = vec![json!({"type": "message", "role": "user",
                                "content": [{"type": "input_text", "text": "q"}]})];
    input.extend(output);
    input.push(json!({"type": "message", "role": "user",
                      "content": [{"type": "input_text", "text": "and doubled?"}]}));
    let client = json!({"model": "m", "stream": true, "input": input});

    for lane in [ResponsesAuthKind::ApiKey, ResponsesAuthKind::BedrockMantle] {
        // Act
        let found = undeclared_findings(&client, lane);

        // Assert
        assert!(found.is_empty(), "{lane:?}: {found:?}");
    }
}

fn chunk(delta: ChunkDelta, finish_reason: Option<&str>) -> ChatChunk {
    ChatChunk {
        id: "msg_01".into(),
        model: "claude-sonnet-4-5".into(),
        choices: vec![ChunkChoice {
            index: 0,
            delta,
            finish_reason: finish_reason.map(str::to_owned),
            matched_stop_sequence: None,
        }],
        usage: None,
        opaque_events: Vec::new(),
        upstream_meta: None,
    }
}

fn text_delta(text: &str) -> ChunkDelta {
    ChunkDelta {
        content: Some(text.into()),
        ..ChunkDelta::default()
    }
}

/// The `output[]` a streaming client records from a Claude lane's reply
/// whose thinking arrived between two runs of its text.
fn streamed_interleaved_output() -> Vec<Value> {
    let ingress = ResponsesIngress;
    let mut state = ingress.new_stream_state(&StreamRequestContext::default());
    let thinking = ChunkDelta {
        reasoning_details: vec![signed_thinking()],
        ..ChunkDelta::default()
    };
    let chunks = [
        chunk(text_delta("44"), None),
        chunk(thinking, None),
        chunk(text_delta("2"), None),
        chunk(ChunkDelta::default(), Some("stop")),
    ];
    let mut events = Vec::new();
    for c in chunks {
        events.extend(ingress.render_chunk(c, state.as_mut()).expect("chunk"));
    }
    events.extend(ingress.render_eos(state.as_mut()));
    let completed = events
        .iter()
        .find(|e| e.event.as_deref() == Some("response.completed"))
        .expect("completed event");
    let body: Value = serde_json::from_str(&completed.data).expect("completed is JSON");
    body["response"]["output"]
        .as_array()
        .expect("output array")
        .clone()
}

#[test]
fn an_echoed_message_then_claude_item_replays_as_one_assistant_turn() {
    // Arrange
    let output = streamed_interleaved_output();
    let kinds: Vec<&str> = output.iter().filter_map(|i| i["type"].as_str()).collect();
    assert_eq!(kinds, ["message", "reasoning"], "{output:?}");

    // Act
    let blocks = anthropic_assistant_blocks(&second_turn(output));

    // Assert
    assert_eq!(
        blocks[0],
        json!({"type": "thinking", "thinking": THINKING, "signature": SIGNATURE})
    );
    assert_eq!(blocks[1]["type"], "text");
    assert_eq!(blocks.len(), 2, "{blocks:?}");
}

/// Where the Responses provider these replays build reads and writes its
/// cookie jar, in a child whose `ROUTECTL_COOKIE_FILE` names a probe.
#[cfg(unix)]
#[test]
fn the_replay_responses_provider_reads_only_its_scratch_jar() {
    use common::cookie_probe::{assert_only_the_scratch_jar_is_read, observe};

    routectl_testkit::cookie_probe::in_child_with_cookie_override(
        module_path!(),
        "the_replay_responses_provider_reads_only_its_scratch_jar",
        |over, home| {
            // Arrange
            let jar = home.join("chatgpt.json");

            // Act
            let seen = observe(over, Some(&jar), || {
                responses_provider(ResponsesAuthKind::ChatgptOauth, &jar)
            });

            // Assert
            assert_only_the_scratch_jar_is_read(&seen);
        },
    );
}
