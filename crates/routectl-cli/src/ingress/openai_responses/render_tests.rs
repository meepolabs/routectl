//! Non-stream renderer tests for the openai-responses ingress.
//!
//! Loaded via `#[path = "render_tests.rs"] mod tests;` in `render.rs`.
//! These pin the canonical `ChatResponse` -> Responses `response` object
//! mapping (the inverse of the egress response parser). Field names and
//! tag values are asserted exactly against the deserialize-side wire
//! types in `routectl-providers/.../response_types.rs`.

use serde_json::{Value, json};

use routectl_core::wire_check::{EditKind, IngressDialect};
use routectl_core::{
    BEDROCK_MANTLE, CODEX_OAUTH, ChatResponse, ContentPart, KnownContentPart, Message,
    MessageContent, MessageItemKey, OPENAI_APIKEY, OPENAI_RESPONSES_V1, ReasoningDetail,
    ReasoningDetailKind, ResponsesEnvelope, ResponsesItemMembers, ResponsesMessageItem,
    ResponsesMessagePart, Role, UpstreamMeta, Usage, schema::Choice,
};

use super::{
    RESERVED_OUTPUT_TEXT_PART, citation_at, declare_status_rebuild, output_text_block,
    render_responses_response, with_part_members,
};
use crate::ingress::ResponseEdits;

// ---------------------------------------------------------------------------
// Builders
// ---------------------------------------------------------------------------

fn assistant_message(content: MessageContent) -> Message {
    Message {
        refusal: None,
        role: Role::Assistant,
        content,
        reasoning: None,
        reasoning_details: Vec::new(),
        name: None,
        tool_call_id: None,
        tool_calls: None,
        extras: serde_json::Map::new(),
    }
}

fn response_with(message: Message, finish_reason: Option<&str>) -> ChatResponse {
    ChatResponse {
        id: "resp_01".into(),
        model: "gpt-5-codex".into(),
        created: 1_700_000_000,
        choices: vec![Choice {
            logprobs: None,
            index: 0,
            message,
            finish_reason: finish_reason.map(str::to_string),
            matched_stop_sequence: None,
        }],
        usage: None,
        routectl_provider: None,
        extras: Default::default(),
        upstream_meta: None,
    }
}

fn render(message: Message, finish_reason: Option<&str>) -> Value {
    render_responses_response(response_with(message, finish_reason)).unwrap()
}

fn text_part(text: &str) -> ContentPart {
    ContentPart::Known(KnownContentPart::Text {
        text: text.to_string(),
        citations: None,
        cache_control: None,
        extras: serde_json::Map::new(),
    })
}

fn responses_detail(kind: ReasoningDetailKind, id: &str, payload: Value) -> ReasoningDetail {
    tagged_detail(kind, id, payload, OPENAI_RESPONSES_V1)
}

fn tagged_detail(
    kind: ReasoningDetailKind,
    id: &str,
    payload: Value,
    format: &str,
) -> ReasoningDetail {
    ReasoningDetail {
        kind,
        id: Some(id.to_string()),
        format: Some(format.to_string()),
        index: None,
        payload,
    }
}

fn output(v: &Value) -> &Vec<Value> {
    v["output"].as_array().expect("output array")
}

// ---------------------------------------------------------------------------
// Top-level shape
// ---------------------------------------------------------------------------

#[test]
fn renders_top_level_response_envelope() {
    // Arrange
    let msg = assistant_message(MessageContent::Text("hello".into()));

    // Act
    let v = render(msg, Some("stop"));

    // Assert
    assert_eq!(v["object"], "response");
    assert_eq!(v["id"], "resp_01");
    assert_eq!(v["created_at"], 1_700_000_000);
    assert_eq!(v["model"], "gpt-5-codex");
    assert!(v["output"].is_array());
}

#[test]
fn text_only_response_emits_output_text_message_item() {
    // Arrange
    let msg = assistant_message(MessageContent::Text("answer".into()));

    // Act
    let v = render(msg, Some("stop"));

    // Assert
    let items = output(&v);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["type"], "message");
    assert_eq!(items[0]["role"], "assistant");
    assert_eq!(items[0]["status"], "completed");
    let blocks = items[0]["content"].as_array().unwrap();
    assert_eq!(blocks.len(), 1);
    assert_eq!(blocks[0]["type"], "output_text");
    assert_eq!(blocks[0]["text"], "answer");
    assert_eq!(blocks[0]["annotations"], json!([]));
}

#[test]
fn empty_text_response_emits_no_message_item() {
    // A finished turn with no renderable content produces an empty
    // output array (not a message item with an empty content array).
    // Arrange
    let msg = assistant_message(MessageContent::Text(String::new()));

    // Act
    let v = render(msg, Some("stop"));

    // Assert
    assert!(output(&v).is_empty());
}

#[test]
fn null_content_response_emits_no_message_item() {
    // Arrange
    let msg = assistant_message(MessageContent::Null);

    // Act
    let v = render(msg, Some("stop"));

    // Assert
    assert!(output(&v).is_empty());
}

#[test]
fn no_choices_response_emits_empty_output() {
    // Arrange: a response with no choices at all (degenerate upstream).
    let resp = ChatResponse {
        id: "resp_x".into(),
        model: "m".into(),
        created: 0,
        choices: vec![],
        usage: None,
        routectl_provider: None,
        extras: Default::default(),
        upstream_meta: None,
    };

    // Act
    let v = render_responses_response(resp).unwrap();

    // Assert
    assert_eq!(v["status"], "completed");
    assert!(output(&v).is_empty());
}

// ---------------------------------------------------------------------------
// status + incomplete_details (inverse of map_finish_reason)
// ---------------------------------------------------------------------------

#[test]
fn finish_stop_maps_to_status_completed_without_incomplete_details() {
    // Act
    let v = render(
        assistant_message(MessageContent::Text("x".into())),
        Some("stop"),
    );

    // Assert
    assert_eq!(v["status"], "completed");
    assert!(v.get("incomplete_details").is_none());
}

#[test]
fn finish_tool_calls_maps_to_status_completed() {
    // A tool-call turn is still a completed response in the Responses
    // shape; the function_call output item carries the tool intent.
    // Act
    let v = render(assistant_message(MessageContent::Null), Some("tool_calls"));

    // Assert
    assert_eq!(v["status"], "completed");
    assert!(v.get("incomplete_details").is_none());
}

#[test]
fn finish_length_maps_to_incomplete_max_output_tokens() {
    // Act
    let v = render(
        assistant_message(MessageContent::Text("trunc".into())),
        Some("length"),
    );

    // Assert
    assert_eq!(v["status"], "incomplete");
    assert_eq!(v["incomplete_details"]["reason"], "max_output_tokens");
}

#[test]
fn finish_content_filter_maps_to_incomplete_content_filter() {
    // Act
    let v = render(
        assistant_message(MessageContent::Null),
        Some("content_filter"),
    );

    // Assert
    assert_eq!(v["status"], "incomplete");
    assert_eq!(v["incomplete_details"]["reason"], "content_filter");
}

#[test]
fn finish_error_maps_to_status_failed() {
    // Act
    let v = render(assistant_message(MessageContent::Null), Some("error"));

    // Assert
    assert_eq!(v["status"], "failed");
    assert!(v.get("incomplete_details").is_none());
}

#[test]
fn unknown_finish_reason_defaults_to_completed() {
    // A finish_reason the egress never emits (or a passthrough) still
    // renders a finished turn rather than an error.
    // Act
    let v = render(
        assistant_message(MessageContent::Text("x".into())),
        Some("some_future_reason"),
    );

    // Assert
    assert_eq!(v["status"], "completed");
    assert!(v.get("incomplete_details").is_none());
}

#[test]
fn missing_finish_reason_defaults_to_completed() {
    // Act
    let v = render(assistant_message(MessageContent::Text("x".into())), None);

    // Assert
    assert_eq!(v["status"], "completed");
}

/// Each edit is declared only for a finish reason whose rebuild can differ
/// from what a Responses upstream sent.
#[test]
fn the_status_rebuild_declares_only_what_it_changes() {
    let status = ("/status", EditKind::Rewrite);
    let details = ("/incomplete_details", EditKind::Remove);
    let reason = ("/incomplete_details/reason", EditKind::Rewrite);
    let rows = [
        (Some("stop"), vec![details]),
        (Some("tool_calls"), vec![details]),
        (Some("error"), vec![details]),
        (Some("length"), vec![]),
        (Some("content_filter"), vec![]),
        (Some("pause_turn"), vec![]),
        (Some("refusal"), vec![]),
        (Some("model_context_window_exceeded"), vec![reason]),
        (Some("guardrail_intervened"), vec![reason]),
        (Some("content_filtered"), vec![reason]),
        (Some("some_future_reason"), vec![status, details]),
        (None, vec![status, details]),
    ];
    for (finish_reason, expected) in rows {
        let mut edits = ResponseEdits::recording();

        // Act
        declare_status_rebuild(finish_reason, &mut edits);

        // Assert
        let declared: Vec<_> = edits
            .as_slice()
            .iter()
            .map(|edit| (edit.path(), edit.kind()))
            .collect();
        assert_eq!(declared, expected, "{finish_reason:?}");
    }
}

// ---------------------------------------------------------------------------
// function_call items (inverse of FunctionCall walk)
// ---------------------------------------------------------------------------

#[test]
fn tool_calls_render_to_function_call_items_with_string_arguments() {
    // Arrange
    let mut msg = assistant_message(MessageContent::Null);
    msg.tool_calls = Some(vec![json!({
        "id": "call_abc",
        "type": "function",
        "function": {"name": "get_weather", "arguments": "{\"loc\":\"Tokyo\"}"}
    })]);

    // Act
    let v = render(msg, Some("tool_calls"));

    // Assert
    let items = output(&v);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["type"], "function_call");
    assert_eq!(items[0]["call_id"], "call_abc");
    assert_eq!(items[0]["name"], "get_weather");
    // arguments stays a JSON STRING on the Responses wire.
    assert_eq!(items[0]["arguments"], "{\"loc\":\"Tokyo\"}");
    assert!(items[0]["arguments"].is_string());
}

#[test]
fn multiple_tool_calls_render_one_item_each_in_order() {
    // Arrange
    let mut msg = assistant_message(MessageContent::Null);
    msg.tool_calls = Some(vec![
        json!({"id": "c1", "type": "function", "function": {"name": "a", "arguments": "{}"}}),
        json!({"id": "c2", "type": "function", "function": {"name": "b", "arguments": "{}"}}),
    ]);

    // Act
    let v = render(msg, Some("tool_calls"));

    // Assert
    let items = output(&v);
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["call_id"], "c1");
    assert_eq!(items[1]["call_id"], "c2");
}

// ---------------------------------------------------------------------------
// reasoning items (inverse of the egress reasoning walk + lift)
// ---------------------------------------------------------------------------

#[test]
fn reasoning_summary_renders_summary_text_block() {
    // Arrange
    let mut msg = assistant_message(MessageContent::Text("ans".into()));
    msg.reasoning_details = vec![responses_detail(
        ReasoningDetailKind::Summary,
        "rs_1",
        json!({"text": "thinking step"}),
    )];

    // Act
    let v = render(msg, Some("stop"));

    // Assert: reasoning item comes first, then the message item.
    let items = output(&v);
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["type"], "reasoning");
    assert_eq!(items[0]["id"], "rs_1");
    let summary = items[0]["summary"].as_array().unwrap();
    assert_eq!(summary.len(), 1);
    assert_eq!(summary[0]["type"], "summary_text");
    assert_eq!(summary[0]["text"], "thinking step");
    assert_eq!(items[1]["type"], "message");
}

#[test]
fn reasoning_text_renders_reasoning_text_content_block() {
    // Arrange
    let mut msg = assistant_message(MessageContent::Null);
    msg.reasoning_details = vec![responses_detail(
        ReasoningDetailKind::Text,
        "rs_1",
        json!({"text": "chain of thought"}),
    )];

    // Act
    let v = render(msg, Some("stop"));

    // Assert
    let items = output(&v);
    assert_eq!(items.len(), 1);
    let content = items[0]["content"].as_array().unwrap();
    assert_eq!(content.len(), 1);
    assert_eq!(content[0]["type"], "reasoning_text");
    assert_eq!(content[0]["text"], "chain of thought");
}

#[test]
fn reasoning_unrecognized_kind_contributes_nothing() {
    // This egress's `reasoning` item has no slot for an arbitrary
    // shape (summary/content/encrypted_content are the complete set),
    // so an unrecognized kind must be dropped -- paired with the
    // recognized-kind test above (same accumulation path) as the
    // positive control.
    let mut msg = assistant_message(MessageContent::Null);
    msg.reasoning_details = vec![responses_detail(
        ReasoningDetailKind::Other("future.kind".to_string()),
        "rs_1",
        json!({"text": "a future shape"}),
    )];

    // Act
    let v = render(msg, Some("stop"));

    // Assert: the reasoning item still exists (id present) but carries
    // neither summary nor content from the unrecognized detail.
    let items = output(&v);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["type"], "reasoning");
    let summary = items[0]["summary"].as_array().unwrap();
    assert!(
        summary.is_empty(),
        "unrecognized kind must not contribute a summary entry: {summary:?}"
    );
    assert!(
        items[0].get("content").is_none(),
        "unrecognized kind must not contribute a content block: {:?}",
        items[0]
    );
}

#[test]
fn first_encrypted_detail_becomes_item_level_signature() {
    // Inverse of the egress: the item-level encrypted_content signature
    // round-trips as a single Encrypted detail. Render must lift it back
    // onto the item, NOT into a content block.
    // Arrange
    let mut msg = assistant_message(MessageContent::Null);
    msg.reasoning_details = vec![responses_detail(
        ReasoningDetailKind::Encrypted,
        "rs_1",
        json!({"encrypted_content": "SIG_PAYLOAD"}),
    )];

    // Act
    let v = render(msg, Some("stop"));

    // Assert
    let items = output(&v);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["encrypted_content"], "SIG_PAYLOAD");
    // No inner content block emitted for the lone signature.
    assert!(items[0].get("content").is_none());
}

#[test]
fn second_encrypted_detail_becomes_inner_reasoning_encrypted_block() {
    // Two Encrypted details on one id: first is the item-level
    // signature, the second is preserved as an inner
    // reasoning_encrypted content block (mirrors lift_reasoning_details).
    // Arrange
    let mut msg = assistant_message(MessageContent::Null);
    msg.reasoning_details = vec![
        responses_detail(
            ReasoningDetailKind::Encrypted,
            "rs_1",
            json!({"encrypted_content": "SIG"}),
        ),
        responses_detail(
            ReasoningDetailKind::Encrypted,
            "rs_1",
            json!({"encrypted_content": "INNER_ENC"}),
        ),
    ];

    // Act
    let v = render(msg, Some("stop"));

    // Assert
    let items = output(&v);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["encrypted_content"], "SIG");
    let content = items[0]["content"].as_array().unwrap();
    assert_eq!(content.len(), 1);
    assert_eq!(content[0]["type"], "reasoning_encrypted");
    assert_eq!(content[0]["encrypted_content"], "INNER_ENC");
}

#[test]
fn full_reasoning_item_round_trips_summary_content_and_signature() {
    // Arrange: a complete reasoning item as the egress would have
    // produced from one upstream Reasoning item (summary + content +
    // item-level signature), all sharing the upstream id.
    let mut msg = assistant_message(MessageContent::Text("answer".into()));
    msg.reasoning_details = vec![
        responses_detail(
            ReasoningDetailKind::Summary,
            "rs_42",
            json!({"text": "step"}),
        ),
        responses_detail(
            ReasoningDetailKind::Text,
            "rs_42",
            json!({"text": "detail"}),
        ),
        responses_detail(
            ReasoningDetailKind::Encrypted,
            "rs_42",
            json!({"encrypted_content": "ENC1"}),
        ),
    ];

    // Act
    let v = render(msg, Some("stop"));

    // Assert: one reasoning item (single id) + one message item.
    let items = output(&v);
    assert_eq!(items.len(), 2);
    let reasoning = &items[0];
    assert_eq!(reasoning["type"], "reasoning");
    assert_eq!(reasoning["id"], "rs_42");
    assert_eq!(reasoning["summary"][0]["text"], "step");
    assert_eq!(reasoning["content"][0]["type"], "reasoning_text");
    assert_eq!(reasoning["content"][0]["text"], "detail");
    assert_eq!(reasoning["encrypted_content"], "ENC1");
}

#[test]
fn reasoning_details_with_distinct_ids_render_separate_items() {
    // Arrange: two reasoning items, each with its own upstream id.
    let mut msg = assistant_message(MessageContent::Null);
    msg.reasoning_details = vec![
        responses_detail(
            ReasoningDetailKind::Summary,
            "rs_a",
            json!({"text": "first"}),
        ),
        responses_detail(
            ReasoningDetailKind::Summary,
            "rs_b",
            json!({"text": "second"}),
        ),
    ];

    // Act
    let v = render(msg, Some("stop"));

    // Assert: grouping by id yields two reasoning items in first-seen
    // order.
    let items = output(&v);
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["id"], "rs_a");
    assert_eq!(items[1]["id"], "rs_b");
}

#[test]
fn foreign_format_reasoning_details_are_skipped() {
    // Reasoning history tagged for another dialect (e.g. anthropic)
    // cannot deserialize into the Responses reasoning shape, so it is
    // dropped rather than emitted with a bogus shape.
    // Arrange
    let mut msg = assistant_message(MessageContent::Text("ans".into()));
    msg.reasoning_details = vec![ReasoningDetail {
        kind: ReasoningDetailKind::Text,
        id: Some("an_1".into()),
        format: Some("anthropic-claude-v1".into()),
        index: None,
        payload: json!({"text": "claude thinking"}),
    }];

    // Act
    let v = render(msg, Some("stop"));

    // Assert: only the message item, no reasoning item.
    let items = output(&v);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["type"], "message");
}

fn assert_lane_tag_renders(tag: &str) {
    // Arrange
    let mut msg = assistant_message(MessageContent::Text("ans".into()));
    msg.reasoning_details = vec![tagged_detail(
        ReasoningDetailKind::Summary,
        "rs_1",
        json!({"text": "thinking step"}),
        tag,
    )];

    // Act
    let v = render(msg, Some("stop"));

    // Assert
    let items = output(&v);
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["type"], "reasoning");
    assert_eq!(items[0]["summary"][0]["text"], "thinking step");
}

#[test]
fn codex_oauth_tagged_reasoning_detail_renders() {
    assert_lane_tag_renders(CODEX_OAUTH);
}

#[test]
fn openai_apikey_tagged_reasoning_detail_renders() {
    assert_lane_tag_renders(OPENAI_APIKEY);
}

#[test]
fn bedrock_mantle_tagged_reasoning_detail_renders() {
    assert_lane_tag_renders(BEDROCK_MANTLE);
}

#[test]
fn compatibility_tagged_reasoning_detail_still_renders() {
    assert_lane_tag_renders(OPENAI_RESPONSES_V1);
}

// ---------------------------------------------------------------------------
// refusal + forward-compat parts
// ---------------------------------------------------------------------------
#[test]
fn refusal_part_renders_refusal_content_block() {
    // Arrange
    let mut extras = serde_json::Map::new();
    extras.insert("refusal".into(), Value::String("cannot help".into()));
    let msg = assistant_message(MessageContent::Parts(vec![ContentPart::Other {
        type_tag: "refusal".into(),
        cache_control: None,
        extras,
    }]));

    // Act
    let v = render(msg, Some("stop"));

    // Assert
    let items = output(&v);
    assert_eq!(items.len(), 1, "a refusal is never lifted to the top level");
    let blocks = items[0]["content"].as_array().unwrap();
    assert_eq!(blocks.len(), 1);
    assert_eq!(blocks[0]["type"], "refusal");
    assert_eq!(blocks[0]["refusal"], "cannot help");
}

fn custom_tool_call_part() -> ContentPart {
    let mut extras = serde_json::Map::new();
    extras.insert("call_id".into(), json!("call_custom_1"));
    extras.insert("name".into(), json!("apply_patch"));
    extras.insert("input".into(), json!("*** Begin Patch\n*** End Patch"));
    extras.insert("status".into(), json!("completed"));
    ContentPart::Other {
        type_tag: "custom_tool_call".into(),
        cache_control: None,
        extras,
    }
}

#[test]
fn unmodeled_other_part_renders_as_top_level_item_with_fields_verbatim() {
    // Arrange
    let msg = assistant_message(MessageContent::Parts(vec![
        text_part("patching"),
        custom_tool_call_part(),
    ]));

    // Act
    let v = render(msg, Some("stop"));

    // Assert
    let items = output(&v);
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["type"], "message");
    let blocks = items[0]["content"].as_array().unwrap();
    assert_eq!(blocks.len(), 1);
    assert_eq!(blocks[0]["type"], "output_text");
    assert_eq!(
        items[1],
        json!({
            "type": "custom_tool_call",
            "call_id": "call_custom_1",
            "name": "apply_patch",
            "input": "*** Begin Patch\n*** End Patch",
            "status": "completed",
        })
    );
}

#[test]
fn unmodeled_other_part_without_message_text_renders_alone() {
    // Arrange
    let msg = assistant_message(MessageContent::Parts(vec![custom_tool_call_part()]));

    // Act
    let v = render(msg, Some("stop"));

    // Assert
    let items = output(&v);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["type"], "custom_tool_call");
}

#[test]
fn output_order_is_reasoning_message_unmodeled_item_function_call() {
    // Arrange
    let mut msg = assistant_message(MessageContent::Parts(vec![
        custom_tool_call_part(),
        text_part("done"),
    ]));
    msg.reasoning_details = vec![responses_detail(
        ReasoningDetailKind::Summary,
        "rs_1",
        json!({"text": "plan"}),
    )];
    msg.tool_calls = Some(vec![json!({
        "id": "call_1", "type": "function",
        "function": {"name": "f", "arguments": "{}"}
    })]);

    // Act
    let v = render(msg, Some("tool_calls"));

    // Assert
    let types: Vec<&str> = output(&v)
        .iter()
        .map(|item| item["type"].as_str().unwrap())
        .collect();
    assert_eq!(
        types,
        ["reasoning", "message", "custom_tool_call", "function_call"]
    );
}

#[test]
fn mixed_text_and_refusal_parts_preserve_order() {
    // Arrange
    let mut extras = serde_json::Map::new();
    extras.insert("refusal".into(), Value::String("no".into()));
    let msg = assistant_message(MessageContent::Parts(vec![
        text_part("first"),
        ContentPart::Other {
            type_tag: "refusal".into(),
            cache_control: None,
            extras,
        },
    ]));

    // Act
    let v = render(msg, Some("stop"));

    // Assert
    let blocks = output(&v)[0]["content"].as_array().unwrap();
    assert_eq!(blocks.len(), 2);
    assert_eq!(blocks[0]["type"], "output_text");
    assert_eq!(blocks[0]["text"], "first");
    assert_eq!(blocks[1]["type"], "refusal");
}

#[test]
fn canonical_refusal_field_renders_as_refusal_content_block() {
    // A ChatResponse where the upstream set msg.refusal (not via a
    // ContentPart::Other) must still produce a refusal block in output[].
    // Regression guard for the dedicated refusal field path in
    // build_message_item.
    // Arrange
    let mut msg = assistant_message(MessageContent::Null);
    msg.refusal = Some("I can't help with that.".into());

    // Act
    let v = render(msg, Some("stop"));

    // Assert: one message item with one refusal block.
    let items = output(&v);
    assert_eq!(items.len(), 1, "expected one message output item");
    assert_eq!(items[0]["type"], "message");
    let blocks = items[0]["content"].as_array().unwrap();
    assert_eq!(blocks.len(), 1);
    assert_eq!(blocks[0]["type"], "refusal");
    assert_eq!(blocks[0]["refusal"], "I can't help with that.");
}

#[test]
fn canonical_refusal_field_appended_after_text_content() {
    // When both text content and msg.refusal are present, the refusal
    // block appears after the text block (not instead of it).
    // Arrange
    let mut msg = assistant_message(MessageContent::Parts(vec![text_part("Preamble.")]));
    msg.refusal = Some("declined".into());

    // Act
    let v = render(msg, Some("stop"));

    // Assert: two blocks in order: output_text, refusal.
    let blocks = output(&v)[0]["content"].as_array().unwrap();
    assert_eq!(blocks.len(), 2);
    assert_eq!(blocks[0]["type"], "output_text");
    assert_eq!(blocks[0]["text"], "Preamble.");
    assert_eq!(blocks[1]["type"], "refusal");
    assert_eq!(blocks[1]["refusal"], "declined");
}

#[test]
fn tool_use_part_is_not_emitted_as_a_content_block() {
    // The egress parses a function_call into BOTH tool_calls and a
    // ToolUse part. The renderer uses tool_calls as the source of truth
    // and must NOT also emit the ToolUse part as a message content block
    // (that would duplicate the call).
    // Arrange
    let mut msg = assistant_message(MessageContent::Parts(vec![
        text_part("here"),
        ContentPart::Known(KnownContentPart::ToolUse {
            id: "call_1".into(),
            name: "f".into(),
            input: json!({}),
            cache_control: None,
            extras: serde_json::Map::new(),
        }),
    ]));
    msg.tool_calls = Some(vec![json!({
        "id": "call_1", "type": "function",
        "function": {"name": "f", "arguments": "{}"}
    })]);

    // Act
    let v = render(msg, Some("tool_calls"));

    // Assert: message item carries only the text block; the call comes
    // from the single function_call item.
    let items = output(&v);
    let message = items.iter().find(|i| i["type"] == "message").unwrap();
    let blocks = message["content"].as_array().unwrap();
    assert_eq!(blocks.len(), 1);
    assert_eq!(blocks[0]["type"], "output_text");
    let fc_count = items
        .iter()
        .filter(|i| i["type"] == "function_call")
        .count();
    assert_eq!(fc_count, 1);
}

#[test]
fn mixed_reasoning_text_and_tool_call_render_in_arrival_order() {
    // Arrange: reasoning + assistant text + a tool call all on one turn.
    let mut msg = assistant_message(MessageContent::Text("done".into()));
    msg.reasoning_details = vec![responses_detail(
        ReasoningDetailKind::Summary,
        "rs_1",
        json!({"text": "plan"}),
    )];
    msg.tool_calls = Some(vec![json!({
        "id": "call_1", "type": "function",
        "function": {"name": "f", "arguments": "{}"}
    })]);

    // Act
    let v = render(msg, Some("tool_calls"));

    // Assert: order is reasoning -> message -> function_call.
    let items = output(&v);
    assert_eq!(items.len(), 3);
    assert_eq!(items[0]["type"], "reasoning");
    assert_eq!(items[1]["type"], "message");
    assert_eq!(items[2]["type"], "function_call");
}

// ---------------------------------------------------------------------------
// usage (inverse of translate_usage)
// ---------------------------------------------------------------------------

#[test]
fn usage_renders_input_output_total_tokens() {
    // Arrange
    let mut resp = response_with(
        assistant_message(MessageContent::Text("x".into())),
        Some("stop"),
    );
    resp.usage = Some(Usage {
        prompt_tokens: 100,
        completion_tokens: 25,
        total_tokens: 125,
        ..Default::default()
    });

    // Act
    let v = render_responses_response(resp).unwrap();

    // Assert
    assert_eq!(v["usage"]["input_tokens"], 100);
    assert_eq!(v["usage"]["output_tokens"], 25);
    assert_eq!(v["usage"]["total_tokens"], 125);
}

#[test]
fn usage_emits_cached_and_reasoning_token_sub_details() {
    // Arrange
    let mut resp = response_with(
        assistant_message(MessageContent::Text("x".into())),
        Some("stop"),
    );
    resp.usage = Some(Usage {
        prompt_tokens: 100,
        completion_tokens: 25,
        total_tokens: 125,
        reasoning_tokens: Some(15),
        cache_read_input_tokens: Some(40),
        ..Default::default()
    });

    // Act
    let v = render_responses_response(resp).unwrap();

    // Assert
    assert_eq!(v["usage"]["input_tokens_details"]["cached_tokens"], 40);
    assert_eq!(v["usage"]["output_tokens_details"]["reasoning_tokens"], 15);
}

#[test]
fn usage_omits_detail_sub_objects_when_sources_absent() {
    // Arrange
    let mut resp = response_with(
        assistant_message(MessageContent::Text("x".into())),
        Some("stop"),
    );
    resp.usage = Some(Usage {
        prompt_tokens: 10,
        completion_tokens: 5,
        total_tokens: 15,
        ..Default::default()
    });

    // Act
    let v = render_responses_response(resp).unwrap();

    // Assert: no empty detail objects on the wire.
    assert!(v["usage"].get("input_tokens_details").is_none());
    assert!(v["usage"].get("output_tokens_details").is_none());
}

#[test]
fn no_usage_omits_usage_object() {
    // Arrange: response with usage None.
    let v = render(
        assistant_message(MessageContent::Text("x".into())),
        Some("stop"),
    );

    // Assert
    assert!(v.get("usage").is_none());
}

// ---------------------------------------------------------------------------
// Upstream message item id
// ---------------------------------------------------------------------------

#[test]
fn complete_render_echoes_upstream_message_item_id() {
    // Arrange: a reasoning item precedes the message item, so the message
    // item is output[1].
    let mut message = assistant_message(MessageContent::Text("answer".into()));
    message.reasoning_details = vec![responses_detail(
        ReasoningDetailKind::Summary,
        "rs_1",
        json!({"text": "t"}),
    )];
    let mut resp = response_with(message, Some("stop"));
    resp.upstream_meta = Some(UpstreamMeta::from_responses_envelope(
        ResponsesEnvelope::of_message_item_id("msg_up_1".into()),
    ));

    // Act
    let v = render_responses_response(resp).unwrap();

    // Assert
    assert_eq!(v["output"][1]["type"], "message");
    assert_eq!(v["output"][1]["id"], "msg_up_1");
}

#[test]
fn complete_render_without_an_envelope_emits_no_message_item_id() {
    // Arrange + Act
    let v = render(
        assistant_message(MessageContent::Text("answer".into())),
        Some("stop"),
    );

    // Assert
    assert_eq!(v["output"][0]["type"], "message");
    assert!(v["output"][0].get("id").is_none());
}

// ---------------------------------------------------------------------------
// namespace on returned calls
// ---------------------------------------------------------------------------

/// A turn calling one tool the client declared in a namespace and one
/// declared flat, rendered with that request's namespace record.
fn render_namespaced_and_flat_calls() -> Value {
    use crate::ingress::openai_responses::ResponsesIngress;
    use crate::ingress::{IngressAdapter, RenderContext, ResponseEdits};

    let mut msg = assistant_message(MessageContent::Null);
    msg.tool_calls = Some(vec![
        json!({"id": "call_ns", "type": "function",
               "function": {"name": "alpha_wait", "arguments": "{}"}}),
        json!({"id": "call_flat", "type": "function",
               "function": {"name": "flat_one", "arguments": "{}"}}),
    ]);
    let ctx = RenderContext {
        tool_namespaces: [("alpha_wait".to_string(), "ns_alpha".to_string())].into(),
    };
    let body = ResponsesIngress
        .render_response_declared(
            response_with(msg, Some("tool_calls")),
            &ctx,
            &mut ResponseEdits::default(),
        )
        .expect("renders");
    serde_json::from_slice(&body).expect("json body")
}

#[test]
fn a_call_to_a_namespaced_tool_carries_its_namespace() {
    // Act
    let v = render_namespaced_and_flat_calls();

    // Assert
    let items = output(&v);
    assert_eq!(items[0]["name"], "alpha_wait");
    assert_eq!(items[0]["namespace"], "ns_alpha", "got: {v}");
}

#[test]
fn a_call_to_a_flat_tool_carries_no_namespace() {
    // Act
    let v = render_namespaced_and_flat_calls();

    // Assert
    let items = output(&v);
    assert_eq!(items[1]["name"], "flat_one");
    assert!(items[1].get("namespace").is_none(), "got: {v}");
}

// ---------------------------------------------------------------------------
// Upstream members the canonical response does not model
// ---------------------------------------------------------------------------

fn object(v: Value) -> serde_json::Map<String, Value> {
    match v {
        Value::Object(map) => map,
        other => panic!("expected an object, got {other}"),
    }
}

/// A response carrying `top_level` on its envelope and `usage_members` on
/// its usage, its carrier stamped with `dialect`.
fn response_with_members(
    dialect: Option<IngressDialect>,
    top_level: Value,
    usage_members: Value,
) -> ChatResponse {
    let mut resp = response_with(
        assistant_message(MessageContent::Text("x".into())),
        Some("stop"),
    );
    let mut envelope = ResponsesEnvelope::default();
    envelope.extras = object(top_level);
    let meta = UpstreamMeta::from_responses_envelope(envelope);
    resp.upstream_meta = Some(match dialect {
        Some(dialect) => meta.with_wire_dialect(dialect),
        None => meta,
    });
    resp.usage = Some(Usage {
        prompt_tokens: 10,
        completion_tokens: 4,
        total_tokens: 14,
        reasoning_tokens: Some(2),
        cache_read_input_tokens: Some(6),
        extras: object(usage_members),
        ..Default::default()
    });
    resp
}

#[test]
fn a_responses_upstream_gets_its_top_level_and_usage_members_back() {
    // Arrange
    let resp = response_with_members(
        Some(IngressDialect::Responses),
        json!({"service_tier": "default", "metadata": {"note": "caf\u{e9}"}}),
        json!({"input_tokens_details": {"cached_tokens": 6, "audio_tokens": 1},
               "output_tokens_details": {"reasoning_tokens": 2, "x": 3},
               "cost": {"usd": 0.01}}),
    );

    // Act
    let v = render_responses_response(resp).unwrap();

    // Assert
    assert_eq!(v["service_tier"], "default");
    assert_eq!(v["metadata"], json!({"note": "caf\u{e9}"}));
    assert_eq!(
        v["usage"],
        json!({"input_tokens": 10, "output_tokens": 4, "total_tokens": 14,
               "input_tokens_details": {"cached_tokens": 6, "audio_tokens": 1},
               "output_tokens_details": {"reasoning_tokens": 2, "x": 3},
               "cost": {"usd": 0.01}})
    );
}

#[test]
fn a_typed_key_wins_over_a_carried_member_of_the_same_name() {
    // (row, carried top-level members, carried usage members)
    let rows = [
        (
            "top-level envelope keys",
            json!({"id": "upstream", "model": "upstream", "status": "failed",
                   "output": [], "usage": {}, "object": "x", "created_at": 1}),
            json!({}),
        ),
        (
            "usage counts",
            json!({}),
            json!({"input_tokens": 999, "output_tokens": 999, "total_tokens": 999}),
        ),
        (
            "typed detail counts",
            json!({}),
            json!({"input_tokens_details": {"cached_tokens": 999},
                   "output_tokens_details": {"reasoning_tokens": 999}}),
        ),
    ];
    for (row, top_level, usage_members) in rows {
        // Arrange
        let resp = response_with_members(Some(IngressDialect::Responses), top_level, usage_members);

        // Act
        let v = render_responses_response(resp).unwrap();

        // Assert
        assert_eq!(v["id"], "resp_01", "{row}");
        assert_eq!(v["model"], "gpt-5-codex", "{row}");
        assert_eq!(v["status"], "completed", "{row}");
        assert_eq!(v["object"], "response", "{row}");
        assert_eq!(v["created_at"], 1_700_000_000, "{row}");
        assert_eq!(v["output"][0]["type"], "message", "{row}");
        assert_eq!(
            v["usage"],
            json!({"input_tokens": 10, "output_tokens": 4, "total_tokens": 14,
                   "input_tokens_details": {"cached_tokens": 6},
                   "output_tokens_details": {"reasoning_tokens": 2}}),
            "{row}"
        );
    }
}

#[test]
fn a_reserved_name_stays_absent_when_the_render_omits_it() {
    // Arrange: no typed cache or reasoning count, no incomplete status.
    let mut resp = response_with_members(
        Some(IngressDialect::Responses),
        json!({"incomplete_details": {"reason": "upstream"}, "error": {"code": "x"}}),
        json!({"input_tokens_details": {"cached_tokens": 5}}),
    );
    let usage = resp.usage.as_mut().expect("usage");
    usage.cache_read_input_tokens = None;

    // Act
    let v = render_responses_response(resp).unwrap();

    // Assert: the carried details object is kept, its typed key is not
    // recreated from it, and the render's own top-level names stay unset.
    assert_eq!(v["usage"]["input_tokens_details"], json!({}));
    assert!(v.get("incomplete_details").is_none());
    assert!(v.get("error").is_none());
}

#[test]
fn members_carried_from_another_dialect_or_unstamped_are_not_rendered() {
    let rows = [
        ("unstamped", None),
        ("anthropic", Some(IngressDialect::Anthropic)),
        ("chat", Some(IngressDialect::Chat)),
    ];
    for (row, dialect) in rows {
        // Arrange
        let resp = response_with_members(
            dialect,
            json!({"service_tier": "default"}),
            json!({"output_tokens_details": {"x": 3}, "cost": 1}),
        );

        // Act
        let v = render_responses_response(resp).unwrap();

        // Assert
        assert!(v.get("service_tier").is_none(), "{row}");
        assert_eq!(
            v["usage"],
            json!({"input_tokens": 10, "output_tokens": 4, "total_tokens": 14,
                   "input_tokens_details": {"cached_tokens": 6},
                   "output_tokens_details": {"reasoning_tokens": 2}}),
            "{row}"
        );
    }
}

// ---------------------------------------------------------------------------
// Output item members the canonical response does not model
// ---------------------------------------------------------------------------

/// A text answer from message item `msg_1` plus one call `call_1`, its
/// carrier stamped with `dialect` and holding `message` / `call` as the
/// two items' members.
fn response_with_item_members(
    dialect: Option<IngressDialect>,
    message: Value,
    call: Value,
) -> ChatResponse {
    let mut msg = assistant_message(MessageContent::Text("x".into()));
    msg.tool_calls = Some(vec![json!({
        "id": "call_1", "type": "function",
        "function": {"name": "f", "arguments": "{}"}
    })]);
    let mut resp = response_with(msg, Some("tool_calls"));
    let mut item_members = ResponsesItemMembers::default();
    item_members.message.insert("msg_1".into(), object(message));
    item_members
        .function_call
        .insert("call_1".into(), object(call));
    let mut envelope = ResponsesEnvelope::default();
    envelope.message_item_id = Some("msg_1".into());
    envelope.item_members = item_members;
    let meta = UpstreamMeta::from_responses_envelope(envelope);
    resp.upstream_meta = Some(match dialect {
        Some(dialect) => meta.with_wire_dialect(dialect),
        None => meta,
    });
    resp
}

#[test]
fn a_responses_upstream_gets_its_message_and_function_call_item_members_back() {
    // Arrange
    let resp = response_with_item_members(
        Some(IngressDialect::Responses),
        json!({"phase": "final_answer", "metadata": {"turn_id": "caf\u{e9}"}}),
        json!({"id": "fc_1", "status": "completed"}),
    );

    // Act
    let v = render_responses_response(resp).unwrap();

    // Assert
    let items = output(&v);
    assert_eq!(
        items[0],
        json!({"type": "message", "id": "msg_1", "role": "assistant", "status": "completed",
               "content": [{"type": "output_text", "text": "x", "annotations": []}],
               "phase": "final_answer", "metadata": {"turn_id": "caf\u{e9}"}})
    );
    assert_eq!(
        items[1],
        json!({"type": "function_call", "call_id": "call_1", "name": "f", "arguments": "{}",
               "id": "fc_1", "status": "completed"})
    );
}

#[test]
fn a_typed_item_member_wins_over_a_carried_one_of_the_same_name() {
    // Arrange: every name each item owns, carried with a foreign value.
    let resp = response_with_item_members(
        Some(IngressDialect::Responses),
        json!({"type": "x", "id": "x", "role": "x", "status": "x", "content": "x",
               "phase": "kept"}),
        json!({"type": "x", "call_id": "x", "name": "x", "arguments": "x",
               "namespace": "x", "status": "kept"}),
    );

    // Act
    let v = render_responses_response(resp).unwrap();

    // Assert
    let items = output(&v);
    assert_eq!(items[0]["type"], "message");
    assert_eq!(items[0]["id"], "msg_1");
    assert_eq!(items[0]["role"], "assistant");
    assert_eq!(items[0]["status"], "completed");
    assert_eq!(items[0]["content"][0]["text"], "x");
    assert_eq!(items[0]["phase"], "kept");
    assert_eq!(items[1]["type"], "function_call");
    assert_eq!(items[1]["call_id"], "call_1");
    assert_eq!(items[1]["name"], "f");
    assert_eq!(items[1]["arguments"], "{}");
    assert!(items[1].get("namespace").is_none(), "{v}");
    assert_eq!(items[1]["status"], "kept");
}

#[test]
fn item_members_carried_from_another_dialect_or_unstamped_are_not_rendered() {
    let rows = [
        ("unstamped", None),
        ("anthropic", Some(IngressDialect::Anthropic)),
        ("chat", Some(IngressDialect::Chat)),
    ];
    for (row, dialect) in rows {
        // Arrange
        let resp = response_with_item_members(
            dialect,
            json!({"phase": "final_answer"}),
            json!({"id": "fc_1", "status": "completed"}),
        );

        // Act
        let v = render_responses_response(resp).unwrap();

        // Assert
        let items = output(&v);
        assert!(items[0].get("phase").is_none(), "{row}: {v}");
        assert!(items[1].get("id").is_none(), "{row}: {v}");
        assert!(items[1].get("status").is_none(), "{row}: {v}");
    }
}

fn response_with_reasoning_members(
    dialect: Option<IngressDialect>,
    carried: Value,
) -> ChatResponse {
    let mut msg = assistant_message(MessageContent::Text("x".into()));
    msg.reasoning_details = vec![responses_detail(
        ReasoningDetailKind::Summary,
        "rs_1",
        json!({"text": "plan"}),
    )];
    let mut resp = response_with(msg, Some("stop"));
    let mut item_members = ResponsesItemMembers::default();
    item_members
        .reasoning
        .insert("rs_1".into(), object(carried));
    let mut envelope = ResponsesEnvelope::default();
    envelope.item_members = item_members;
    let meta = UpstreamMeta::from_responses_envelope(envelope);
    resp.upstream_meta = Some(match dialect {
        Some(dialect) => meta.with_wire_dialect(dialect),
        None => meta,
    });
    resp
}

#[test]
fn a_reasoning_item_keeps_the_empty_content_array_its_upstream_sent() {
    // Arrange
    let resp = response_with_reasoning_members(
        Some(IngressDialect::Responses),
        json!({"content": [], "status": "completed"}),
    );

    // Act
    let v = render_responses_response(resp).unwrap();

    // Assert
    assert_eq!(
        output(&v)[0],
        json!({"type": "reasoning", "id": "rs_1",
               "summary": [{"type": "summary_text", "text": "plan"}],
               "content": [], "status": "completed"})
    );
}

#[test]
fn a_carried_content_array_never_replaces_the_rendered_one_or_reaches_another_dialect() {
    // A non-empty carried `content` is the render's to write, never the
    // carrier's; another dialect's or an unstamped carrier renders nothing.
    let rows = [
        (
            "non-empty carried",
            Some(IngressDialect::Responses),
            json!({"content": [{"type": "x"}]}),
        ),
        ("unstamped", None, json!({"content": []})),
        (
            "anthropic",
            Some(IngressDialect::Anthropic),
            json!({"content": []}),
        ),
        ("chat", Some(IngressDialect::Chat), json!({"content": []})),
    ];
    for (row, dialect, carried) in rows {
        // Arrange
        let resp = response_with_reasoning_members(dialect, carried);

        // Act
        let v = render_responses_response(resp).unwrap();

        // Assert
        assert!(output(&v)[0].get("content").is_none(), "{row}: {v}");
    }
}

/// Each output item's reserved names, which the egress also leaves out of
/// the item's carried members, are exactly the members the real item
/// builders write, every optional member present.
#[test]
fn each_output_items_reserved_names_are_what_its_builder_writes() {
    use std::collections::BTreeMap;
    let reasoning = super::build_reasoning_items(&[
        ReasoningDetail {
            kind: ReasoningDetailKind::Summary,
            id: Some("rs_1".into()),
            format: Some(OPENAI_RESPONSES_V1.into()),
            index: Some(0),
            payload: json!({"text": "s"}),
        },
        ReasoningDetail {
            kind: ReasoningDetailKind::Text,
            id: Some("rs_1".into()),
            format: Some(OPENAI_RESPONSES_V1.into()),
            index: Some(1),
            payload: json!({"text": "t"}),
        },
        ReasoningDetail {
            kind: ReasoningDetailKind::Encrypted,
            id: Some("rs_1".into()),
            format: Some(OPENAI_RESPONSES_V1.into()),
            index: Some(2),
            payload: json!({"encrypted_content": "sig"}),
        },
    ])
    .remove(0);
    let call = super::stamp_namespace(
        super::function_call_item(&json!({"id": "c1", "type": "function",
                                          "function": {"name": "f", "arguments": "{}"}})),
        &BTreeMap::from([("f".to_owned(), "ns".to_owned())]),
    );
    let rows: [(&str, Value, &[&str]); 3] = [
        (
            "message",
            super::message_item(Some("msg_1"), "completed", Vec::new()),
            super::RESERVED_MESSAGE_ITEM,
        ),
        ("function_call", call, super::RESERVED_FUNCTION_CALL_ITEM),
        ("reasoning", reasoning, super::RESERVED_REASONING_ITEM),
    ];
    for (row, item, reserved) in rows {
        let mut written: Vec<&str> = item
            .as_object()
            .expect("object")
            .keys()
            .map(String::as_str)
            .collect();
        let mut reserved = reserved.to_vec();
        written.sort_unstable();
        reserved.sort_unstable();
        assert_eq!(written, reserved, "{row}");
    }
}

/// The `/error` Remove declarations a complete render of a response that
/// finished with `finish_reason` makes, and whether its body has `error`.
fn error_declarations(finish_reason: &str) -> (Vec<routectl_core::wire_check::EditKind>, bool) {
    let mut edits = crate::ingress::ResponseEdits::recording();
    let body = super::render_responses_response_declared(
        response_with(
            assistant_message(MessageContent::Text("ok".into())),
            Some(finish_reason),
        ),
        &std::collections::BTreeMap::new(),
        &mut edits,
    )
    .expect("renders");
    let kinds = edits
        .as_slice()
        .iter()
        .filter(|edit| edit.path() == "/error")
        .map(routectl_core::wire_check::DeclaredEdit::kind)
        .collect();
    (kinds, body.get("error").is_some())
}

#[test]
fn a_complete_render_declares_the_error_it_omits_unless_the_response_failed() {
    use routectl_core::wire_check::EditKind;

    let rows = [
        ("completed", "stop", vec![EditKind::Remove]),
        ("incomplete", "length", vec![EditKind::Remove]),
        ("failed", "error", vec![]),
    ];
    for (name, finish_reason, want) in rows {
        let (declared, has_error) = error_declarations(finish_reason);

        assert_eq!(declared, want, "{name}");
        assert!(!has_error, "{name}: the complete render writes no error");
    }
}

/// A status the finish reason names is the upstream's own, so only one the
/// render makes up is declared.
#[test]
fn a_complete_render_declares_a_status_only_when_it_makes_one_up() {
    let rows = [
        ("stop", false),
        ("length", false),
        ("pause_turn", false),
        ("a reason of the future", true),
    ];
    for (finish_reason, is_declared) in rows {
        let mut edits = crate::ingress::ResponseEdits::recording();
        super::render_responses_response_declared(
            response_with(
                assistant_message(MessageContent::Text("ok".into())),
                Some(finish_reason),
            ),
            &std::collections::BTreeMap::new(),
            &mut edits,
        )
        .expect("renders");

        let declared = edits.as_slice().iter().any(|edit| edit.path() == "/status");

        assert_eq!(declared, is_declared, "{finish_reason}");
    }
}

// ---------------------------------------------------------------------------
// output_text part members
// ---------------------------------------------------------------------------

/// The message item `msg_1` holding the text parts of `lens`, by position.
fn first_item(lens: &[(u32, usize)]) -> Vec<ResponsesMessageItem> {
    let mut item = ResponsesMessageItem::new(MessageItemKey::Id("msg_1".into()), "msg_1");
    let part = |(index, len): &(u32, usize)| (*index, ResponsesMessagePart::Text { len: *len });
    item.parts = lens.iter().map(part).collect();
    vec![item]
}

/// The text answer `x` of the message `items`, its carrier stamped with
/// `dialect` and holding `parts` as part members, each under its item key
/// and part position.
fn response_with_part_members(
    dialect: Option<IngressDialect>,
    items: Vec<ResponsesMessageItem>,
    parts: Vec<(MessageItemKey, u32, Value)>,
) -> ChatResponse {
    let mut resp = response_with(
        assistant_message(MessageContent::Text("x".into())),
        Some("stop"),
    );
    let mut envelope = ResponsesEnvelope::default();
    envelope.message_item_id = Some("msg_1".into());
    envelope.message_items = items;
    for (key, index, members) in parts {
        envelope
            .item_members
            .message_parts
            .insert((key, index), object(members));
    }
    let meta = UpstreamMeta::from_responses_envelope(envelope);
    resp.upstream_meta = Some(match dialect {
        Some(dialect) => meta.with_wire_dialect(dialect),
        None => meta,
    });
    resp
}

fn logprobs(value: i64) -> Value {
    json!({"logprobs": [{"token": "x", "logprob": value}]})
}

#[test]
fn a_responses_upstream_gets_its_output_text_logprobs_back() {
    // Arrange
    let resp = response_with_part_members(
        Some(IngressDialect::Responses),
        first_item(&[(0, 1)]),
        vec![(MessageItemKey::Id("msg_1".into()), 0, logprobs(-1))],
    );

    // Act
    let v = render_responses_response(resp).unwrap();

    // Assert
    assert_eq!(
        output(&v)[0]["content"],
        json!([{"type": "output_text", "text": "x", "annotations": [],
                "logprobs": [{"token": "x", "logprob": -1}]}])
    );
}

/// A part takes the members of the upstream part it is, and of no other. When
/// the named items do not account for exactly the answer's text, the answer is
/// one item whose part takes none.
#[test]
fn a_part_takes_only_the_members_of_the_one_upstream_part_it_is() {
    let first = || MessageItemKey::Id("msg_1".into());
    let rows = [
        (
            "a second item",
            first_item(&[(0, 1)]),
            MessageItemKey::Ordinal(1),
            0,
        ),
        ("another position", first_item(&[(0, 1)]), first(), 1),
        ("no item named", Vec::new(), first(), 0),
        (
            "more text than the answer",
            first_item(&[(0, 2)]),
            first(),
            0,
        ),
        (
            "less text than the answer",
            first_item(&[(0, 0)]),
            first(),
            0,
        ),
    ];
    for (row, items, key, index) in rows {
        // Arrange
        let parts = vec![(key, index, logprobs(-2))];
        let resp = response_with_part_members(Some(IngressDialect::Responses), items, parts);

        // Act
        let v = render_responses_response(resp).unwrap();

        // Assert
        assert_eq!(
            output(&v)[0]["content"],
            json!([{"type": "output_text", "text": "x", "annotations": []}]),
            "{row}"
        );
    }
}

/// A refusal beside the text never takes a text part's members: only the
/// `output_text` part does, and only when it is the item's one text part.
#[test]
fn a_refusal_part_takes_no_part_members() {
    // Arrange
    let mut resp = response_with_part_members(
        Some(IngressDialect::Responses),
        first_item(&[(0, 1)]),
        vec![(MessageItemKey::Id("msg_1".into()), 0, logprobs(-1))],
    );
    resp.choices[0].message.content = MessageContent::Null;
    resp.choices[0].message.refusal = Some("no".into());

    // Act
    let v = render_responses_response(resp).unwrap();

    // Assert
    assert_eq!(
        output(&v)[0]["content"],
        json!([{"type": "refusal", "refusal": "no"}])
    );
}

#[test]
fn a_carried_part_member_replaces_no_text_or_type_and_fills_an_empty_annotations_list() {
    // Arrange
    let resp = response_with_part_members(
        Some(IngressDialect::Responses),
        first_item(&[(0, 1)]),
        vec![(
            MessageItemKey::Id("msg_1".into()),
            0,
            json!({"type": "carried", "text": "carried", "annotations": ["carried"],
                   "logprobs": []}),
        )],
    );

    // Act
    let v = render_responses_response(resp).unwrap();

    // Assert
    assert_eq!(
        output(&v)[0]["content"],
        json!([{"type": "output_text", "text": "x", "annotations": ["carried"],
                "logprobs": []}])
    );
}

/// A client sends the entry back, so it holds OpenAI's own members alone.
#[test]
fn a_placed_citation_holds_the_members_of_openais_entry_and_no_other() {
    let citation = json!({"type": "url_citation", "url": "https://example.com/a", "title": "t",
        "start_index": 0, "end_index": 2, "cited_text": "c", "encrypted_index": "e"});

    let placed = citation_at(&citation, 3);

    assert_eq!(
        placed,
        json!({"type": "url_citation", "url": "https://example.com/a", "title": "t",
               "start_index": 3, "end_index": 5})
    );
}

/// Converted citations win over a carried list, and a carried value that is no
/// list is left out.
#[test]
fn a_carried_list_fills_only_an_empty_annotations_list() {
    let rows = [
        (json!(["own"]), json!(["carried"]), json!(["own"])),
        (json!([]), json!(["carried"]), json!(["carried"])),
        (json!([]), json!("carried"), json!([])),
    ];
    for (own, carried, expected) in rows {
        let part = output_text_block("x", own.as_array().expect("a list").clone());
        let members = object(json!({"annotations": carried}));
        let part = with_part_members(part, Some(&members));
        assert_eq!(part["annotations"], expected, "{own} {carried}");
    }
}

#[test]
fn the_reserved_part_names_are_what_the_render_writes() {
    let mut written: Vec<String> = output_text_block("x", Vec::new())
        .as_object()
        .expect("part object")
        .keys()
        .cloned()
        .collect();
    let mut reserved: Vec<String> = RESERVED_OUTPUT_TEXT_PART
        .iter()
        .map(|name| (*name).to_owned())
        .collect();
    written.sort_unstable();
    reserved.sort_unstable();
    assert_eq!(written, reserved);
}

#[test]
fn part_members_carried_from_another_dialect_or_unstamped_are_not_rendered() {
    let rows = [
        ("unstamped", None),
        ("anthropic", Some(IngressDialect::Anthropic)),
        ("chat", Some(IngressDialect::Chat)),
    ];
    for (row, dialect) in rows {
        // Arrange
        let resp = response_with_part_members(
            dialect,
            first_item(&[(0, 1)]),
            vec![(MessageItemKey::Id("msg_1".into()), 0, logprobs(-1))],
        );

        // Act
        let v = render_responses_response(resp).unwrap();

        // Assert
        assert!(
            output(&v)[0]["content"][0].get("logprobs").is_none(),
            "{row}: {v}"
        );
    }
}

// ---------------------------------------------------------------------------
// Claude thinking as a reasoning item
// ---------------------------------------------------------------------------

const CLAUDE_SIGNATURE: &str = "EqQBCkYIBxgCKkDsignature";

fn claude_thinking(id: &str, text: &str) -> ReasoningDetail {
    tagged_detail(
        ReasoningDetailKind::Text,
        id,
        json!({"text": text, "signature": CLAUDE_SIGNATURE}),
        "anthropic-claude-v1",
    )
}

fn claude_redacted(id: &str) -> ReasoningDetail {
    tagged_detail(
        ReasoningDetailKind::Encrypted,
        id,
        json!({"data": "opaque-redacted"}),
        "anthropic-claude-v1",
    )
}

#[test]
fn signed_claude_thinking_renders_as_a_reasoning_item_before_the_message() {
    // Arrange
    let mut msg = assistant_message(MessageContent::Text("ans".into()));
    msg.reasoning_details = vec![
        claude_thinking("th_1", "first thought"),
        claude_thinking("th_2", "second thought"),
    ];

    // Act
    let v = render(msg, Some("stop"));

    // Assert
    let envelope =
        routectl_core::reasoning_envelope::wrap("anthropic-claude-v1", None, CLAUDE_SIGNATURE);
    let items = output(&v);
    assert_eq!(items.len(), 3, "{v}");
    for (at, (id, text)) in [("th_1", "first thought"), ("th_2", "second thought")]
        .into_iter()
        .enumerate()
    {
        assert_eq!(
            items[at],
            json!({
                "type": "reasoning",
                "id": id,
                "summary": [{"type": "summary_text", "text": text}],
                "encrypted_content": envelope,
            })
        );
    }
    assert_eq!(items[2]["type"], "message");
}

#[test]
fn a_reply_with_redacted_thinking_renders_none_of_its_claude_reasoning() {
    // Arrange
    let mut msg = assistant_message(MessageContent::Text("ans".into()));
    msg.reasoning_details = vec![claude_thinking("th_1", "visible"), claude_redacted("th_2")];

    // Act
    let v = render(msg, Some("stop"));

    // Assert
    let items = output(&v);
    assert_eq!(items.len(), 1, "{v}");
    assert_eq!(items[0]["type"], "message");
    assert!(!v.to_string().contains("opaque-redacted"), "{v}");
}

#[test]
fn claude_and_responses_reasoning_keep_their_arrival_order() {
    // Arrange
    let mut msg = assistant_message(MessageContent::Text("ans".into()));
    msg.reasoning_details = vec![
        responses_detail(ReasoningDetailKind::Summary, "rs_1", json!({"text": "a"})),
        claude_thinking("th_1", "b"),
        responses_detail(ReasoningDetailKind::Summary, "rs_1", json!({"text": "c"})),
    ];

    // Act
    let v = render(msg, Some("stop"));

    // Assert: the Responses group keeps its first-seen slot.
    let ids: Vec<&str> = output(&v)
        .iter()
        .filter_map(|item| item["id"].as_str())
        .collect();
    assert_eq!(ids, vec!["rs_1", "th_1"], "{v}");
}
