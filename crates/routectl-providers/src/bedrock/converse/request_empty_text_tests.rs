//! Converse refuses a message-level text content block whose text is empty,
//! for every model. These rows drive `normalize_request` through every path
//! that writes a message-level `{text}` block and pin the emitted
//! `messages` array exactly, so an absence is never satisfied by an empty
//! body.
//!
//! Imported via `#[path = "request_empty_text_tests.rs"] mod
//! tests_empty_text;` from `request.rs`.

use super::super::normalize_request;
use crate::bedrock::{BedrockApiShape, BedrockConfig, BedrockCreds};
use routectl_core::cache_control::CacheControl;
use routectl_core::{
    ChatRequest, ContentPart, KnownContentPart, Message, MessageContent, ReasoningDetail,
    ReasoningDetailKind, Role,
};
use serde_json::{Value, json};

fn fake_cfg() -> BedrockConfig {
    BedrockConfig {
        id: "bedrock:test-converse".into(),
        region: "us-west-2".into(),
        model_id: "anthropic.claude-sonnet-4-5".into(),
        api_shape: BedrockApiShape::Converse,
        creds: BedrockCreds::BearerKey { key: "test".into() },
        user_agent: None,
        header_extras: Vec::new(),
    }
}

fn msg(role: Role, content: MessageContent) -> Message {
    Message {
        refusal: None,
        role,
        content,
        reasoning: None,
        reasoning_details: vec![],
        name: None,
        tool_call_id: None,
        tool_calls: None,
        extras: serde_json::Map::new(),
    }
}

fn text(t: &str) -> MessageContent {
    MessageContent::Text(t.into())
}

fn text_part(t: &str, cache_control: Option<CacheControl>) -> ContentPart {
    ContentPart::Known(KnownContentPart::Text {
        text: t.into(),
        citations: None,
        cache_control,
        extras: serde_json::Map::new(),
    })
}

fn pdf_part() -> ContentPart {
    ContentPart::Known(KnownContentPart::Document {
        source: json!({
            "type": "base64",
            "media_type": "application/pdf",
            "data": "JVBERi0xLjQK",
        }),
        title: Some("report".into()),
        citations: None,
        cache_control: None,
        extras: serde_json::Map::new(),
    })
}

fn calc_call() -> Option<Vec<Value>> {
    Some(vec![json!({
        "id": "call_1",
        "type": "function",
        "function": {"name": "calc", "arguments": "{\"expr\":\"2+2\"}"}
    })])
}

fn assistant_calling_calc(content: MessageContent) -> Message {
    Message {
        tool_calls: calc_call(),
        ..msg(Role::Assistant, content)
    }
}

fn tool_result(content: MessageContent) -> Message {
    Message {
        tool_call_id: Some("call_1".into()),
        ..msg(Role::Tool, content)
    }
}

fn signed_reasoning() -> ReasoningDetail {
    ReasoningDetail {
        kind: ReasoningDetailKind::Text,
        id: None,
        format: Some(crate::anthropic_api::ANTHROPIC_FORMAT.to_string()),
        index: Some(0),
        payload: json!({"text": "add the numbers", "signature": "sig_abc"}),
    }
}

fn calc_tool_use() -> Value {
    json!({"toolUse": {"toolUseId": "call_1", "name": "calc", "input": {"expr": "2+2"}}})
}

fn calc_tool_result(content: Value) -> Value {
    json!({"toolResult": {"toolUseId": "call_1", "content": content}})
}

fn cache_point() -> Value {
    json!({"cachePoint": {"type": "default", "ttl": "5m"}})
}

/// Every message-level block whose `text` member is the empty string.
/// Blocks nested inside `toolResult.content` are a different AWS member and
/// are not scanned here.
fn empty_message_text_blocks(body: &Value) -> Vec<(usize, usize)> {
    let mut found = Vec::new();
    for (m, message) in body["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
    {
        for (b, block) in message["content"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
        {
            if block.get("text").and_then(Value::as_str) == Some("") {
                found.push((m, b));
            }
        }
    }
    found
}

#[test]
fn no_message_level_text_block_is_empty_on_any_writer_path() {
    let rows: Vec<(&str, Vec<Message>, Value)> = vec![
        (
            "user empty flat text",
            vec![msg(Role::User, text("")), msg(Role::User, text("hello"))],
            json!([{"role": "user", "content": [{"text": "hello"}]}]),
        ),
        (
            "user empty text part",
            vec![msg(
                Role::User,
                MessageContent::Parts(vec![text_part("", None), text_part("hello", None)]),
            )],
            json!([{"role": "user", "content": [{"text": "hello"}]}]),
        ),
        (
            "unrecognized role empty flat text",
            vec![
                msg(Role::Other("developer".into()), text("")),
                msg(Role::User, text("hello")),
            ],
            json!([{"role": "user", "content": [{"text": "hello"}]}]),
        ),
        (
            "assistant empty content with tool_calls",
            vec![
                msg(Role::User, text("calc 2+2")),
                assistant_calling_calc(text("")),
                tool_result(text("4")),
            ],
            json!([
                {"role": "user", "content": [{"text": "calc 2+2"}]},
                {"role": "assistant", "content": [calc_tool_use()]},
                {"role": "user", "content": [calc_tool_result(json!([{"text": "4"}]))]},
            ]),
        ),
        (
            "assistant reasoning then empty text part with tool_calls",
            vec![
                msg(Role::User, text("calc 2+2")),
                Message {
                    reasoning_details: vec![signed_reasoning()],
                    ..assistant_calling_calc(MessageContent::Parts(vec![text_part("", None)]))
                },
                tool_result(text("4")),
            ],
            json!([
                {"role": "user", "content": [{"text": "calc 2+2"}]},
                {"role": "assistant", "content": [
                    {"reasoningContent": {"reasoningText": {
                        "text": "add the numbers", "signature": "sig_abc"
                    }}},
                    calc_tool_use(),
                ]},
                {"role": "user", "content": [calc_tool_result(json!([{"text": "4"}]))]},
            ]),
        ),
        (
            "assistant empty flat text between user turns",
            vec![
                msg(Role::User, text("first")),
                msg(Role::Assistant, text("")),
                msg(Role::User, text("second")),
            ],
            json!([{"role": "user", "content": [{"text": "first"}, {"text": "second"}]}]),
        ),
        (
            "empty cached text part after a real block keeps its cachePoint there",
            vec![msg(
                Role::User,
                MessageContent::Parts(vec![
                    text_part("hello", None),
                    text_part("", Some(CacheControl::ephemeral_5m())),
                ]),
            )],
            json!([{"role": "user", "content": [{"text": "hello"}, cache_point()]}]),
        ),
        (
            "empty cached text part after a cached block leaves one cachePoint",
            vec![msg(
                Role::User,
                MessageContent::Parts(vec![
                    text_part("hello", Some(CacheControl::ephemeral_5m())),
                    text_part("", Some(CacheControl::ephemeral_5m())),
                ]),
            )],
            json!([{"role": "user", "content": [{"text": "hello"}, cache_point()]}]),
        ),
        (
            "empty cached text part opening the first turn drops its cachePoint",
            vec![msg(
                Role::User,
                MessageContent::Parts(vec![
                    text_part("", Some(CacheControl::ephemeral_5m())),
                    text_part("hello", None),
                ]),
            )],
            json!([{"role": "user", "content": [{"text": "hello"}]}]),
        ),
        (
            "empty cached text part opening a turn moves its cachePoint to the prior turn",
            vec![
                msg(Role::User, text("first")),
                msg(Role::Assistant, text("reply")),
                msg(
                    Role::User,
                    MessageContent::Parts(vec![
                        text_part("", Some(CacheControl::ephemeral_5m())),
                        text_part("next", None),
                    ]),
                ),
            ],
            json!([
                {"role": "user", "content": [{"text": "first"}]},
                {"role": "assistant", "content": [{"text": "reply"}, cache_point()]},
                {"role": "user", "content": [{"text": "next"}]},
            ]),
        ),
        (
            "assistant reasoning then empty cached text part drops its cachePoint",
            vec![
                msg(Role::User, text("calc 2+2")),
                Message {
                    reasoning_details: vec![signed_reasoning()],
                    ..assistant_calling_calc(MessageContent::Parts(vec![text_part(
                        "",
                        Some(CacheControl::ephemeral_5m()),
                    )]))
                },
                tool_result(text("4")),
            ],
            json!([
                {"role": "user", "content": [{"text": "calc 2+2"}]},
                {"role": "assistant", "content": [
                    {"reasoningContent": {"reasoningText": {
                        "text": "add the numbers", "signature": "sig_abc"
                    }}},
                    calc_tool_use(),
                ]},
                {"role": "user", "content": [calc_tool_result(json!([{"text": "4"}]))]},
            ]),
        ),
        (
            "empty cached text opening a turn after a reasoning-only assistant turn drops its cachePoint",
            vec![
                msg(Role::User, text("first")),
                Message {
                    reasoning_details: vec![signed_reasoning()],
                    ..msg(Role::Assistant, text(""))
                },
                msg(
                    Role::User,
                    MessageContent::Parts(vec![
                        text_part("", Some(CacheControl::ephemeral_5m())),
                        text_part("next", None),
                    ]),
                ),
            ],
            json!([
                {"role": "user", "content": [{"text": "first"}]},
                {"role": "assistant", "content": [
                    {"reasoningContent": {"reasoningText": {
                        "text": "add the numbers", "signature": "sig_abc"
                    }}},
                ]},
                {"role": "user", "content": [{"text": "next"}]},
            ]),
        ),
        (
            "document-only user turn gets a non-empty text sibling",
            vec![msg(Role::User, MessageContent::Parts(vec![pdf_part()]))],
            json!([{"role": "user", "content": [
                {"text": "."},
                {"document": {"format": "pdf", "name": "report", "source": {"bytes": "JVBERi0xLjQK"}}},
            ]}]),
        ),
        (
            "document beside an empty text part gets a non-empty text sibling",
            vec![msg(
                Role::User,
                MessageContent::Parts(vec![text_part("", None), pdf_part()]),
            )],
            json!([{"role": "user", "content": [
                {"text": "."},
                {"document": {"format": "pdf", "name": "report", "source": {"bytes": "JVBERi0xLjQK"}}},
            ]}]),
        ),
        (
            "control: non-empty and whitespace-only text survive unchanged",
            vec![
                msg(Role::User, text("hello")),
                msg(
                    Role::Assistant,
                    MessageContent::Parts(vec![text_part("answer", None), text_part(" ", None)]),
                ),
            ],
            json!([
                {"role": "user", "content": [{"text": "hello"}]},
                {"role": "assistant", "content": [{"text": "answer"}, {"text": " "}]},
            ]),
        ),
    ];

    let mut failures = Vec::new();
    for (row, messages, expected) in rows {
        // Arrange
        let req = ChatRequest {
            model: "anthropic.claude-sonnet-4-5".into(),
            messages: messages.into(),
            ..Default::default()
        };

        // Act
        let body = normalize_request(&fake_cfg(), &req).unwrap();

        // Assert
        let empty = empty_message_text_blocks(&body);
        if !empty.is_empty() {
            failures.push(format!("{row}: empty text block at {empty:?}: {body}"));
        } else if body["messages"] != expected {
            failures.push(format!("{row}: got {}", body["messages"]));
        }
    }
    assert!(
        failures.is_empty(),
        "failing rows:\n{}",
        failures.join("\n")
    );
}

/// An empty tool output still forwards as one empty text member inside
/// `toolResult.content`: that member is not a message-level text block, and
/// Converse requires the content array to hold at least one element.
#[test]
fn an_empty_tool_output_keeps_its_empty_text_member_inside_the_tool_result() {
    for (row, content) in [
        ("empty flat text", text("")),
        ("null content", MessageContent::Null),
    ] {
        // Arrange
        let req = ChatRequest {
            model: "anthropic.claude-sonnet-4-5".into(),
            messages: vec![
                msg(Role::User, text("calc 2+2")),
                assistant_calling_calc(MessageContent::Null),
                tool_result(content),
            ]
            .into(),
            ..Default::default()
        };

        // Act
        let body = normalize_request(&fake_cfg(), &req).unwrap();

        // Assert
        assert_eq!(
            body["messages"][2],
            json!({"role": "user", "content": [calc_tool_result(json!([{"text": ""}]))]}),
            "{row}: got {body}"
        );
    }
}
