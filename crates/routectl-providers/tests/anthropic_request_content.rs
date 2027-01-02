//! Content a client sends inside a turn reaches the final body of every
//! Anthropic-shaped egress (anthropic-api, its Bedrock Mantle lane, and
//! Bedrock Invoke) whole and in order: tool results, cache markers, replayed
//! reasoning, citations and document titles.

#![cfg(feature = "bedrock")]

use routectl_core::{ChatRequest, RequestProvenance};
use serde_json::{Value, json};

mod anthropic_lanes;
use anthropic_lanes::LANES;

/// `members` as a canonical request from a client of `provenance`.
fn request(provenance: RequestProvenance, members: Value) -> ChatRequest {
    let mut body = json!({"model": "claude-opus-4-8", "max_tokens": 2048});
    body.as_object_mut()
        .expect("request object")
        .extend(members.as_object().expect("request members").clone());
    let mut req: ChatRequest = serde_json::from_value(body).expect("canonical request");
    req.routectl_internal.provenance = provenance;
    req
}

fn image() -> Value {
    json!({"type": "image", "source": {
        "type": "base64", "media_type": "image/png", "data": "iVBORw0KGgo=",
    }})
}

/// A failed result keeps `is_error` and the order of its nested blocks, and
/// the successful one beside it gains no flag. An id outside the wire's
/// charset is rewritten the same way on the call and on its result.
#[test]
fn a_failed_tool_result_keeps_its_error_flag_and_nested_order_on_every_lane() {
    let rows = [
        ("wire-safe id", "toolu_1", "toolu_1"),
        ("rewritten id", "call.foo:1", "esc_call_2efoo_3a1"),
    ];
    let messages = |failed_id: &str| {
        json!([
            {"role": "user", "content": "take a screenshot"},
            {"role": "assistant", "content": [
                {"type": "tool_use", "id": failed_id, "name": "screenshot", "input": {"tab": 1}},
                {"type": "tool_use", "id": "toolu_2", "name": "ls", "input": {}},
            ]},
            {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": failed_id, "is_error": true, "content": [
                    {"type": "text", "text": "the page crashed"},
                    image(),
                ]},
                {"type": "tool_result", "tool_use_id": "toolu_2", "content": "src"},
            ]},
        ])
    };
    for lane in LANES {
        for (name, sent_id, wire_id) in rows {
            // Arrange
            let req = request(
                RequestProvenance::AnthropicIngress,
                json!({"messages": messages(sent_id)}),
            );

            // Act
            let body = (lane.normalize)(&req);

            // Assert
            assert_eq!(
                body["messages"],
                messages(wire_id),
                "{} / {name}",
                lane.name
            );
        }
    }
}

/// The caller's markers stay on the blocks they were put on, each with its
/// own ttl, and no unmarked block gains one. A top-level marker beside them
/// adds none either: Invoke has no top-level marker and would place it on
/// the last block, which already carries the caller's.
#[test]
fn caller_cache_markers_on_tool_blocks_and_images_keep_position_and_ttl_on_every_lane() {
    let mut marked_image = image();
    marked_image["cache_control"] = json!({"type": "ephemeral"});
    let messages = json!([
        {"role": "user", "content": "take a screenshot"},
        {"role": "assistant", "content": [
            {"type": "text", "text": "on it"},
            {"type": "tool_use", "id": "toolu_1", "name": "screenshot", "input": {"tab": 1},
             "cache_control": {"type": "ephemeral", "ttl": "1h"}},
        ]},
        {"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "toolu_1", "content": "saved",
             "cache_control": {"type": "ephemeral", "ttl": "1h"}},
            {"type": "text", "text": "compare with this"},
            marked_image,
        ]},
    ]);
    let top_level = json!({"type": "ephemeral", "ttl": "5m"});
    for lane in LANES {
        for marked_top_level in [false, true] {
            // Arrange
            let mut members = json!({"messages": messages});
            if marked_top_level {
                members["cache_control"] = top_level.clone();
            }
            let req = request(RequestProvenance::AnthropicIngress, members);

            // Act
            let body = (lane.normalize)(&req);

            // Assert
            let row = format!("{} / top-level marker {marked_top_level}", lane.name);
            assert_eq!(body["messages"], messages, "{row}");
            let sent_top_level =
                (marked_top_level && lane.name != "bedrock-invoke").then_some(&top_level);
            assert_eq!(body.get("cache_control"), sent_top_level, "{row}");
        }
    }
}

/// A replayed assistant turn ships its signed reasoning first, by index
/// rather than by position in the array, then its content in order. A call
/// is sent once whether the turn carries it in both channels or only in
/// `tool_calls`.
#[test]
fn a_replayed_assistant_turn_keeps_reasoning_text_and_call_order_on_every_lane() {
    let text = json!({"type": "text", "text": "listing"});
    let call = json!({"type": "tool_use", "id": "call_1", "name": "ls", "input": {"dir": "src"}});
    let rows = [
        ("call in both channels", json!([text, call])),
        ("call only in tool_calls", json!([text])),
    ];
    for lane in LANES {
        for (name, content) in &rows {
            // Arrange
            let req = request(
                RequestProvenance::OpenaiIngress,
                json!({"messages": [
                    {"role": "user", "content": "list the files"},
                    {
                        "role": "assistant",
                        "content": content,
                        "reasoning_details": [
                            {"type": "reasoning.text", "format": "anthropic-claude-v1",
                             "index": 1, "text": "then the path", "signature": "sig-second"},
                            {"type": "reasoning.text", "format": "anthropic-claude-v1",
                             "index": 0, "text": "first the tool", "signature": "sig-first"},
                        ],
                        "tool_calls": [{"id": "call_1", "type": "function",
                            "function": {"name": "ls", "arguments": "{\"dir\":\"src\"}"}}],
                    },
                    {"role": "tool", "tool_call_id": "call_1", "content": "lib.rs"},
                ]}),
            );

            // Act
            let body = (lane.normalize)(&req);

            // Assert
            assert_eq!(
                body["messages"],
                json!([
                    {"role": "user", "content": "list the files"},
                    {"role": "assistant", "content": [
                        {"type": "thinking", "thinking": "first the tool",
                         "signature": "sig-first"},
                        {"type": "thinking", "thinking": "then the path",
                         "signature": "sig-second"},
                        text,
                        call,
                    ]},
                    {"role": "user", "content": [
                        {"type": "tool_result", "tool_use_id": "call_1", "content": "lib.rs"},
                    ]},
                ]),
                "{} / {name}",
                lane.name
            );
        }
    }
}

/// Citations on a text block, and the title and citations setting of a
/// document, reach the wire. The blocks without them gain none.
#[test]
fn text_citations_and_document_title_reach_the_wire_on_every_lane() {
    let messages = json!([
        {"role": "user", "content": [
            {"type": "document", "title": "Field notes", "citations": {"enabled": true},
             "source": {"type": "text", "media_type": "text/plain", "data": "grass is green"}},
            {"type": "document",
             "source": {"type": "text", "media_type": "text/plain", "data": "untitled"}},
            {"type": "text", "text": "what color is grass?"},
        ]},
        {"role": "assistant", "content": [
            {"type": "text", "text": "Green", "citations": [
                {"type": "char_location", "cited_text": "grass is green", "document_index": 0,
                 "document_title": "Field notes", "start_char_index": 0, "end_char_index": 14},
            ]},
            {"type": "text", "text": ", as noted."},
        ]},
        {"role": "user", "content": "and the sky?"},
    ]);
    for lane in LANES {
        // Arrange
        let req = request(
            RequestProvenance::AnthropicIngress,
            json!({"messages": messages}),
        );

        // Act
        let body = (lane.normalize)(&req);

        // Assert
        assert_eq!(body["messages"], messages, "{}", lane.name);
    }
}

/// Citations on a system block reach the wire. The client's billing block
/// beside it is still removed, and the plain block gains no citations.
#[test]
fn system_block_citations_reach_the_wire_without_the_billing_block_on_every_lane() {
    let cited = json!({"type": "text", "text": "cite the notes", "citations": {"enabled": true}});
    let plain = json!({"type": "text", "text": "be brief"});
    for lane in LANES {
        // Arrange
        let req = request(
            RequestProvenance::AnthropicIngress,
            json!({
                "system": [
                    {"type": "text", "text": "x-anthropic-billing-header: v=1; fp=abc"},
                    cited,
                    plain,
                ],
                "messages": [{"role": "user", "content": "hi"}],
            }),
        );

        // Act
        let body = (lane.normalize)(&req);

        // Assert
        assert_eq!(body["system"], json!([cited, plain]), "{}", lane.name);
    }
}
