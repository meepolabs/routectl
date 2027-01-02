//! Per-field translation tests for `super::request::translate`.
//!
//! Lives in a sibling file so `request_tests.rs` stays under the
//! project's 800-line ceiling. Imported via `#[path =
//! "request_tests_field_translation.rs"] mod tests_field_translation;`
//! from `request.rs`.
//!
//! Coverage:
//!   - `{"type":"none"}` Anthropic-object tool_choice suppresses
//!     the entire toolConfig (not just toolChoice).
//!   - `req.provider_extras` merges into
//!     additionalModelRequestFields, with managed-key shielding.
//!   - A canonical Document content block prepends an empty
//!     {text} sibling when no Text exists in the same message.
//!   - Role::Tool Parts of type Image / Document dispatch
//!     through the typed translator (no opaque Json wrap).
//!   - Client anthropic_beta flags reach additionalModelRequestFields
//!     verbatim, and the per-provider floor ships as on Invoke.

use super::super::normalize_request;
use crate::bedrock::{BedrockApiShape, BedrockConfig, BedrockCreds};
use routectl_core::{
    ChatRequest, ContentPart, CustomTool, KnownContentPart, Message, MessageContent, Role, ToolDef,
};
use serde_json::json;

fn fake_cfg() -> BedrockConfig {
    BedrockConfig {
        id: "bedrock:test-converse".into(),
        region: "us-west-2".into(),
        model_id: "anthropic.claude-haiku-4-5".into(),
        api_shape: BedrockApiShape::Converse,
        creds: BedrockCreds::BearerKey { key: "test".into() },
        user_agent: None,
        header_extras: Vec::new(),
    }
}

fn user_msg(text: &str) -> Message {
    Message {
        refusal: None,
        role: Role::User,
        content: MessageContent::Text(text.into()),
        reasoning: None,
        reasoning_details: vec![],
        name: None,
        tool_call_id: None,
        tool_calls: None,
        extras: serde_json::Map::new(),
    }
}

// ---------------------------------------------------------------------------
// Anthropic-object {"type":"none"} tool_choice
// ---------------------------------------------------------------------------

#[test]
fn anthropic_object_none_tool_choice_suppresses_tool_config_entirely() {
    // Arrange: the Anthropic-object form {"type":"none"} must
    // suppress the entire toolConfig, identical to the bare-string
    // "none" suppression. Converse defaults toolChoice to `auto`
    // when tools is set but toolChoice isn't -- so emitting
    // tools-without-toolChoice would let the model call tools the
    // caller forbade.
    let cfg = fake_cfg();
    let req = ChatRequest {
        model: "anthropic.claude-haiku-4-5".into(),
        messages: vec![user_msg("hi")].into(),
        tools: Some(vec![ToolDef::Custom(CustomTool {
            name: "calc".into(),
            description: None,
            input_schema: json!({"type": "object"}),
            cache_control: None,
            defer_loading: None,
            strict: None,
            type_tag: None,
            extras: serde_json::Map::new(),
            chat_function: None,
        })]),
        tool_choice: Some(json!({"type": "none"})),
        ..Default::default()
    };

    let body = normalize_request(&cfg, &req).unwrap();

    assert!(
        body.get("toolConfig").is_none(),
        "expected toolConfig entirely suppressed under {{type:\"none\"}}, got: {body}"
    );
}

// ---------------------------------------------------------------------------
// provider_extras merge into additionalModelRequestFields
// ---------------------------------------------------------------------------

#[test]
fn provider_extras_merge_into_additional_model_request_fields() {
    // Arrange: a custom forward-compat field (the Anthropic ingress
    // sweeps unknown top-level keys into provider_extras) must
    // survive to additionalModelRequestFields verbatim. Without this
    // merge, fields like `context_management` and `output_config.format`
    // disappear silently between ingress and Converse egress. Only
    // `mcp_servers` is dropped; see
    // `forward_compat_keys_pass_through_and_mcp_servers_drops_on_converse`
    // for that contract. The client `metadata` fingerprint is stripped
    // unconditionally on this seam (see
    // `client_metadata_fingerprint_skipped_from_converse_bag`).
    let cfg = fake_cfg();
    let req = ChatRequest {
        model: "anthropic.claude-haiku-4-5".into(),
        messages: vec![user_msg("hi")].into(),
        provider_extras: Some(json!({
            "context_management": {"strategy": "summarize"},
            "metadata": {"user_id": "u-1"},
            "top_k": 40,
        })),
        ..Default::default()
    };

    let body = normalize_request(&cfg, &req).unwrap();

    let bag = body["additionalModelRequestFields"]
        .as_object()
        .expect("expected bag with provider_extras");
    assert_eq!(
        bag["context_management"]["strategy"], "summarize",
        "got {body}"
    );
    assert!(
        !bag.contains_key("metadata"),
        "client metadata fingerprint must be stripped on the Converse seam: {body}"
    );
    assert_eq!(bag["top_k"], 40, "got {body}");
}

#[test]
fn forward_compat_keys_pass_through_and_mcp_servers_drops_on_converse() {
    // Arrange: the Anthropic ingress's forward-compat sweep forwards
    // unknown top-level keys (e.g. `mcp_servers`, `container`,
    // `diagnostics`) into provider_extras. Every one reaches the bag
    // unchanged except `mcp_servers`, which Bedrock cannot represent.
    let cfg = fake_cfg();
    let req = ChatRequest {
        model: "anthropic.claude-haiku-4-5".into(),
        messages: vec![user_msg("hi")].into(),
        provider_extras: Some(json!({
            "context_management": {"strategy": "summarize"},
            "mcp_servers": [{"url": "https://example.com"}],
            "container": "my-container",
            "diagnostics": {"trace_id": "abc"},
        })),
        ..Default::default()
    };

    let body = normalize_request(&cfg, &req).unwrap();
    let bag = body["additionalModelRequestFields"]
        .as_object()
        .expect("expected bag");

    // Assert
    assert_eq!(
        bag["context_management"],
        json!({"strategy": "summarize"}),
        "got {body}"
    );
    assert_eq!(bag["container"], json!("my-container"), "got {body}");
    assert_eq!(bag["diagnostics"], json!({"trace_id": "abc"}), "got {body}");
    assert!(
        !bag.contains_key("mcp_servers"),
        "mcp_servers leaked through: {body}"
    );
}

#[test]
fn provider_extras_cannot_override_managed_keys_on_converse() {
    // Arrange: an attempt to inject managed-key overrides via
    // provider_extras (e.g. a malicious or careless caller setting
    // `provider_extras = {"thinking": ...}`) must drop the keys
    // with a WARN, mirroring managed_keys::is_managed_key.
    let cfg = fake_cfg();
    let req = ChatRequest {
        model: "anthropic.claude-haiku-4-5".into(),
        messages: vec![user_msg("hi")].into(),
        provider_extras: Some(json!({
            "thinking": {"type": "evil"},
            "anthropic_beta": ["pwn"],
            // long-tail key MUST pass through:
            "top_k": 40,
        })),
        ..Default::default()
    };

    let body = normalize_request(&cfg, &req).unwrap();

    let bag = body
        .get("additionalModelRequestFields")
        .and_then(|v| v.as_object());
    if let Some(b) = bag {
        assert!(
            b.get("thinking").is_none_or(|v| v["type"] != "evil"),
            "thinking override leaked: {body}"
        );
        // Long-tail extras DO land.
        assert_eq!(b["top_k"], 40, "got {body}");
    }
}

// ---------------------------------------------------------------------------
// Document content block prepends sibling Text
// ---------------------------------------------------------------------------

#[test]
fn document_with_existing_text_sibling_does_not_prepend_empty_text() {
    // Arrange: when the user turn already has a sibling text block,
    // ensure_document_has_text_sibling is a no-op -- no extra empty
    // Text is prepended.
    let cfg = fake_cfg();
    let req = ChatRequest {
        model: "anthropic.claude-haiku-4-5".into(),
        messages: vec![Message {
            refusal: None,
            role: Role::User,
            content: MessageContent::Parts(vec![
                ContentPart::Known(KnownContentPart::Text {
                    text: "see the attached report".into(),
                    citations: None,
                    cache_control: None,
                    extras: serde_json::Map::new(),
                }),
                ContentPart::Known(KnownContentPart::Document {
                    source: json!({
                        "type": "base64",
                        "media_type": "application/pdf",
                        "data": "JVBERi0xLjQK",
                    }),
                    title: None,
                    citations: None,
                    cache_control: None,
                    extras: serde_json::Map::new(),
                }),
            ]),
            reasoning: None,
            reasoning_details: vec![],
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extras: serde_json::Map::new(),
        }]
        .into(),
        ..Default::default()
    };

    let body = normalize_request(&cfg, &req).unwrap();

    let blocks = body["messages"][0]["content"].as_array().unwrap();
    assert_eq!(blocks.len(), 2, "got {body}");
    assert_eq!(blocks[0]["text"], "see the attached report", "got {body}");
    assert!(blocks[1].get("document").is_some(), "got {body}");
}

// ---------------------------------------------------------------------------
// Role::Tool Image / Document parts dispatch through typed translator
// ---------------------------------------------------------------------------

#[test]
fn role_tool_with_image_parts_uses_image_variant_not_json_wrap() {
    // Arrange: canonical Role::Tool with a Parts content array
    // carrying an Image part. The naive Json wrap would surface
    // the canonical schema upstream and Claude 3+ on Converse
    // rejects the malformed shape. Image parts must dispatch
    // through the typed translator so AWS sees the {image:{format,
    // source:{bytes}}} shape on the toolResult content array.
    let cfg = fake_cfg();
    let req = ChatRequest {
        model: "anthropic.claude-haiku-4-5".into(),
        messages: vec![
            user_msg("look at this"),
            Message {
                refusal: None,
                role: Role::Tool,
                content: MessageContent::Parts(vec![
                    ContentPart::Known(KnownContentPart::Text {
                        text: "see attached".into(),
                        citations: None,
                        cache_control: None,
                        extras: serde_json::Map::new(),
                    }),
                    ContentPart::Known(KnownContentPart::Image {
                        source: json!({
                            "type": "base64",
                            "media_type": "image/png",
                            "data": "AAAA",
                        }),
                        cache_control: None,
                        extras: serde_json::Map::new(),
                    }),
                ]),
                reasoning: None,
                reasoning_details: vec![],
                name: None,
                tool_call_id: Some("toolu_X".into()),
                tool_calls: None,
                extras: serde_json::Map::new(),
            },
        ]
        .into(),
        ..Default::default()
    };

    let body = normalize_request(&cfg, &req).unwrap();

    let messages = body["messages"].as_array().unwrap();
    let tool_msg = messages
        .iter()
        .find(|m| {
            m["content"]
                .as_array()
                .is_some_and(|c| c.iter().any(|b| b.get("toolResult").is_some()))
        })
        .expect("expected synthesized tool_result message");
    let arr = tool_msg["content"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|b| b.get("toolResult"))
        .expect("toolResult block")["content"]
        .as_array()
        .unwrap();
    assert_eq!(arr.len(), 2, "got {body}");
    assert_eq!(arr[0]["text"], "see attached", "got {body}");
    let img = &arr[1]["image"];
    assert_eq!(img["format"], "png", "got {body}");
    assert_eq!(img["source"]["bytes"], "AAAA", "got {body}");
}

#[test]
fn role_tool_with_document_parts_uses_document_variant_not_json_wrap() {
    // Arrange: canonical Role::Tool with a Parts content array
    // carrying a Document part. AWS expects the document variant
    // {document: {format, name, source: {bytes}}}, NOT a Json wrap
    // of the canonical Document part.
    let cfg = fake_cfg();
    let req = ChatRequest {
        model: "anthropic.claude-haiku-4-5".into(),
        messages: vec![
            user_msg("review the report"),
            Message {
                refusal: None,
                role: Role::Tool,
                content: MessageContent::Parts(vec![ContentPart::Known(
                    KnownContentPart::Document {
                        source: json!({
                            "type": "base64",
                            "media_type": "application/pdf",
                            "data": "JVBERi0xLjQK",
                        }),
                        title: Some("report.pdf".into()),
                        citations: None,
                        cache_control: None,
                        extras: serde_json::Map::new(),
                    },
                )]),
                reasoning: None,
                reasoning_details: vec![],
                name: None,
                tool_call_id: Some("toolu_doc".into()),
                tool_calls: None,
                extras: serde_json::Map::new(),
            },
        ]
        .into(),
        ..Default::default()
    };

    let body = normalize_request(&cfg, &req).unwrap();

    let messages = body["messages"].as_array().unwrap();
    let tool_msg = messages
        .iter()
        .find(|m| {
            m["content"]
                .as_array()
                .is_some_and(|c| c.iter().any(|b| b.get("toolResult").is_some()))
        })
        .expect("expected synthesized tool_result message");
    let arr = tool_msg["content"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|b| b.get("toolResult"))
        .expect("toolResult block")["content"]
        .as_array()
        .unwrap();
    assert_eq!(arr.len(), 1, "got {body}");
    let doc = &arr[0]["document"];
    assert_eq!(doc["format"], "pdf", "got {body}");
    assert_eq!(doc["name"], "report-pdf", "got {body}");
    assert_eq!(doc["source"]["bytes"], "JVBERi0xLjQK", "got {body}");
}

// ---------------------------------------------------------------------------
// anthropic_beta on Converse (matches Invoke)
// ---------------------------------------------------------------------------

#[test]
fn client_anthropic_beta_outside_every_list_reaches_additional_fields_verbatim() {
    // Arrange: client flags no operator list or withheld set names, one of
    // them unknown to any release, in the order the client sent them.
    let cfg = fake_cfg();
    let req = ChatRequest {
        model: "anthropic.claude-haiku-4-5".into(),
        messages: vec![user_msg("hi")].into(),
        anthropic_beta: vec![
            "context-1m-2025-08-07".into(),
            "made-up-flag".into(),
            "interleaved-thinking-2025-05-14".into(),
        ],
        ..Default::default()
    };

    // Act
    let body = normalize_request(&cfg, &req).unwrap();

    // Assert
    assert_eq!(
        body["additionalModelRequestFields"]["anthropic_beta"],
        json!([
            "context-1m-2025-08-07",
            "made-up-flag",
            "interleaved-thinking-2025-05-14"
        ]),
        "every client flag must reach the Converse bag verbatim and in order"
    );
}

#[test]
fn header_extras_pinned_beta_survives_its_withhold_on_converse() {
    // Arrange: the router unions a `header_extras["anthropic-beta"]` pin into
    // the request's betas and records it as the operator floor. Withholding
    // the same flag must not remove it: the operator asserted it.
    let cfg = fake_cfg();
    let mut req = ChatRequest {
        model: "anthropic.claude-haiku-4-5".into(),
        messages: vec![user_msg("hi")].into(),
        anthropic_beta: vec!["future-flag-2099".into()],
        ..Default::default()
    };
    req.routectl_internal.operator_betas = vec!["future-flag-2099".into()];
    req.routectl_internal.withheld_betas =
        std::iter::once("future-flag-2099".to_string()).collect();

    let body = normalize_request(&cfg, &req).unwrap();

    let bag = body["additionalModelRequestFields"]
        .as_object()
        .expect("expected bag");
    let strs: Vec<&str> = bag["anthropic_beta"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(
        strs.contains(&"future-flag-2099"),
        "operator-asserted flag was filtered out on Converse: {strs:?}"
    );
}

// ---------------------------------------------------------------------------
// thinking + redacted_thinking translate to AWS reasoningContent
// ---------------------------------------------------------------------------

#[test]
fn thinking_block_with_signature_translates_to_converse_reasoning_text() {
    // Arrange: a multi-turn assistant replay carrying a Thinking
    // content block. AWS Converse expects the prior reasoning to
    // ride as `{reasoningContent: {reasoningText: {text, signature}}}`.
    let cfg = fake_cfg();
    let req = ChatRequest {
        model: "anthropic.claude-haiku-4-5".into(),
        messages: vec![
            user_msg("question"),
            Message {
                refusal: None,
                role: Role::Assistant,
                content: MessageContent::Parts(vec![
                    ContentPart::Known(KnownContentPart::Thinking {
                        thinking: "let me think".into(),
                        signature: Some("sig_abc".into()),
                        extras: serde_json::Map::new(),
                    }),
                    ContentPart::Known(KnownContentPart::Text {
                        text: "answer".into(),
                        citations: None,
                        cache_control: None,
                        extras: serde_json::Map::new(),
                    }),
                ]),
                reasoning: None,
                reasoning_details: vec![],
                name: None,
                tool_call_id: None,
                tool_calls: None,
                extras: serde_json::Map::new(),
            },
        ]
        .into(),
        ..Default::default()
    };

    // Act
    let body = normalize_request(&cfg, &req).unwrap();

    // Assert: the assistant message's first content block is a
    // reasoningContent with a reasoningText carrying the verbatim
    // signature.
    let messages = body["messages"].as_array().unwrap();
    let assistant = messages
        .iter()
        .find(|m| m["role"] == "assistant")
        .expect("missing assistant message");
    let content = assistant["content"].as_array().unwrap();
    assert_eq!(
        content[0]["reasoningContent"]["reasoningText"]["text"],
        "let me think"
    );
    assert_eq!(
        content[0]["reasoningContent"]["reasoningText"]["signature"],
        "sig_abc"
    );
    // And the trailing text block survives intact.
    assert_eq!(content[1]["text"], "answer");
}

/// `reasoningText.signature` is an optional wire member, and some models
/// refuse a request that holds it at all. An empty signature says the same as
/// none, so the member is left out for both; any other value rides as sent.
#[test]
fn thinking_block_signature_is_left_out_only_when_absent_or_empty() {
    for (row, signature, expected) in [
        ("absent", None, None),
        ("empty", Some(String::new()), None),
        ("blank", Some(" ".to_string()), Some(json!(" "))),
    ] {
        // Arrange
        let cfg = fake_cfg();
        let req = ChatRequest {
            model: "anthropic.claude-haiku-4-5".into(),
            messages: vec![
                user_msg("q"),
                Message {
                    refusal: None,
                    role: Role::Assistant,
                    content: MessageContent::Parts(vec![ContentPart::Known(
                        KnownContentPart::Thinking {
                            thinking: "unsigned thought".into(),
                            signature,
                            extras: serde_json::Map::new(),
                        },
                    )]),
                    reasoning: None,
                    reasoning_details: vec![],
                    name: None,
                    tool_call_id: None,
                    tool_calls: None,
                    extras: serde_json::Map::new(),
                },
            ]
            .into(),
            ..Default::default()
        };

        // Act
        let body = normalize_request(&cfg, &req)
            .unwrap_or_else(|e| panic!("{row} signature must not fail the request, got: {e}"));

        // Assert
        let reasoning_text =
            &body["messages"][1]["content"][0]["reasoningContent"]["reasoningText"];
        assert_eq!(
            reasoning_text["text"], "unsigned thought",
            "{row} signature"
        );
        assert_eq!(
            reasoning_text.get("signature"),
            expected.as_ref(),
            "{row} signature: {body}"
        );
    }
}

#[test]
fn redacted_thinking_translates_to_converse_redacted_content() {
    // Arrange: redacted thinking carries safety-redacted reasoning
    // bytes in canonical schema. They round-trip into AWS as
    // `{reasoningContent: {redactedContent: <base64>}}` -- pass-through
    // verbatim, no signature.
    let cfg = fake_cfg();
    let req = ChatRequest {
        model: "anthropic.claude-haiku-4-5".into(),
        messages: vec![
            user_msg("q"),
            Message {
                refusal: None,
                role: Role::Assistant,
                content: MessageContent::Parts(vec![
                    ContentPart::Known(KnownContentPart::RedactedThinking {
                        data: "AAECAwQF".into(),
                        extras: serde_json::Map::new(),
                    }),
                    ContentPart::Known(KnownContentPart::Text {
                        text: "ok".into(),
                        citations: None,
                        cache_control: None,
                        extras: serde_json::Map::new(),
                    }),
                ]),
                reasoning: None,
                reasoning_details: vec![],
                name: None,
                tool_call_id: None,
                tool_calls: None,
                extras: serde_json::Map::new(),
            },
        ]
        .into(),
        ..Default::default()
    };

    // Act
    let body = normalize_request(&cfg, &req).unwrap();

    // Assert
    let assistant = body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "assistant")
        .unwrap();
    let content = assistant["content"].as_array().unwrap();
    assert_eq!(
        content[0]["reasoningContent"]["redactedContent"],
        "AAECAwQF"
    );
    // No reasoningText sibling on the redacted variant.
    assert!(
        content[0]["reasoningContent"]
            .get("reasoningText")
            .is_none()
    );
}

#[test]
fn multi_turn_assistant_replay_with_thinking_round_trips_through_converse() {
    // Arrange: the canonical multi-turn shape that triggers AWS 400s
    // pre-fix -- assistant message carrying [Thinking, Text, ToolUse]
    // followed by a user-role tool_result, then a user follow-up.
    // With the fix, the assistant's reasoningContent block rides
    // verbatim and AWS accepts the second-turn replay.
    let cfg = fake_cfg();
    let req = ChatRequest {
        model: "anthropic.claude-haiku-4-5".into(),
        messages: vec![
            user_msg("what is the weather in Tokyo?"),
            Message {
                refusal: None,
                role: Role::Assistant,
                content: MessageContent::Parts(vec![
                    ContentPart::Known(KnownContentPart::Thinking {
                        thinking: "user wants weather; I'll call the tool".into(),
                        signature: Some("sig_round1".into()),
                        extras: serde_json::Map::new(),
                    }),
                    ContentPart::Known(KnownContentPart::Text {
                        text: "Let me check.".into(),
                        citations: None,
                        cache_control: None,
                        extras: serde_json::Map::new(),
                    }),
                    ContentPart::Known(KnownContentPart::ToolUse {
                        id: "tu_1".into(),
                        name: "get_weather".into(),
                        input: json!({"location": "Tokyo"}),
                        cache_control: None,
                        extras: serde_json::Map::new(),
                    }),
                ]),
                reasoning: None,
                reasoning_details: vec![],
                name: None,
                tool_call_id: None,
                tool_calls: None,
                extras: serde_json::Map::new(),
            },
            Message {
                refusal: None,
                role: Role::Tool,
                content: MessageContent::Text("sunny, 22C".into()),
                reasoning: None,
                reasoning_details: vec![],
                name: None,
                tool_call_id: Some("tu_1".into()),
                tool_calls: None,
                extras: serde_json::Map::new(),
            },
        ]
        .into(),
        ..Default::default()
    };

    // Act
    let body = normalize_request(&cfg, &req).unwrap();

    // Assert: assistant message carries reasoningContent + text +
    // toolUse in order, and the tool message lands as a synthesized
    // user-role toolResult.
    let messages = body["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 3);
    assert_eq!(messages[0]["role"], "user");
    assert_eq!(messages[1]["role"], "assistant");
    let assistant_content = messages[1]["content"].as_array().unwrap();
    assert_eq!(
        assistant_content[0]["reasoningContent"]["reasoningText"]["text"],
        "user wants weather; I'll call the tool"
    );
    assert_eq!(
        assistant_content[0]["reasoningContent"]["reasoningText"]["signature"],
        "sig_round1"
    );
    // strip_text_after_tool_use removes trailing text after a tool_use
    // but the leading text before the tool_use survives.
    assert_eq!(assistant_content[1]["text"], "Let me check.");
    assert_eq!(assistant_content[2]["toolUse"]["toolUseId"], "tu_1");
    // Tool message becomes a synthesized user-role toolResult.
    assert_eq!(messages[2]["role"], "user");
    assert_eq!(messages[2]["content"][0]["toolResult"]["toolUseId"], "tu_1");
}

// ---------------------------------------------------------------------------
// true round-trip: response -> canonical -> request
// ---------------------------------------------------------------------------

#[test]
fn response_to_request_round_trip_preserves_thinking_signature_text_and_tool_use() {
    // Arrange: a synthetic AWS Converse response body that contains a
    // reasoningContent block (with a real signature value), a text block,
    // and a toolUse block. This mirrors the actual shape returned by
    // Claude on Bedrock Converse when interleaved-thinking is on.
    let cfg = fake_cfg();
    let raw_response = json!({
        "output": {
            "message": {
                "role": "assistant",
                "content": [
                    {"reasoningContent": {
                        "reasoningText": {
                            "text": "I should call get_weather to answer",
                            "signature": "rt_sig_roundtrip_abc123"
                        }
                    }},
                    {"text": "Let me check the weather."},
                    {"toolUse": {
                        "toolUseId": "tu_rt_1",
                        "name": "get_weather",
                        "input": {"location": "Osaka"}
                    }}
                ]
            }
        },
        "stopReason": "tool_use"
    });

    // Act (step 1): decode the response into a canonical ChatResponse.
    let chat_response =
        super::super::normalize_response("bedrock:test-converse", raw_response).unwrap();

    // Verify the response decoded correctly before the round-trip.
    let resp_msg = &chat_response.choices[0].message;
    let rd = &resp_msg.reasoning_details;
    assert_eq!(rd.len(), 1, "expected one reasoning_detail from response");
    let sig_from_resp = rd[0].payload["signature"].as_str().unwrap();
    assert_eq!(sig_from_resp, "rt_sig_roundtrip_abc123");

    // Step 2: reconstruct a canonical ChatRequest by promoting the
    // response content + reasoning_details back into a new assistant
    // Message (this mirrors what a multi-turn orchestrator does when
    // replaying the prior turn). The reasoning block must use the
    // signature extracted from reasoning_details.
    let assistant_parts = match &resp_msg.content {
        MessageContent::Parts(p) => {
            // Prepend the Thinking block reconstructed from reasoning_details.
            let mut parts = vec![ContentPart::Known(KnownContentPart::Thinking {
                thinking: rd[0].payload["text"].as_str().unwrap_or("").to_string(),
                signature: Some(sig_from_resp.to_string()),
                extras: serde_json::Map::new(),
            })];
            parts.extend_from_slice(p);
            parts
        }
        MessageContent::Text(t) => {
            // Pure-text response (shouldn't happen here, but be safe).
            vec![
                ContentPart::Known(KnownContentPart::Thinking {
                    thinking: rd[0].payload["text"].as_str().unwrap_or("").to_string(),
                    signature: Some(sig_from_resp.to_string()),
                    extras: serde_json::Map::new(),
                }),
                ContentPart::Known(KnownContentPart::Text {
                    text: t.clone(),
                    citations: None,
                    cache_control: None,
                    extras: serde_json::Map::new(),
                }),
            ]
        }
        MessageContent::Null => vec![],
    };

    let tool_result_msg = Message {
        refusal: None,
        role: Role::Tool,
        content: MessageContent::Text("rainy, 18C".into()),
        reasoning: None,
        reasoning_details: vec![],
        name: None,
        tool_call_id: Some("tu_rt_1".into()),
        tool_calls: None,
        extras: serde_json::Map::new(),
    };

    let req = ChatRequest {
        model: "anthropic.claude-haiku-4-5".into(),
        messages: vec![
            user_msg("what is the weather in Osaka?"),
            Message {
                refusal: None,
                role: Role::Assistant,
                content: MessageContent::Parts(assistant_parts),
                reasoning: None,
                reasoning_details: vec![],
                name: None,
                tool_call_id: None,
                tool_calls: None,
                extras: serde_json::Map::new(),
            },
            tool_result_msg,
        ]
        .into(),
        ..Default::default()
    };

    // Act (step 3): translate the reconstructed request to a Converse body.
    let body = normalize_request(&cfg, &req).unwrap();

    // Assert: assistant message carries:
    //   [0] reasoningContent.reasoningText with the ORIGINAL signature
    //   [1] text block
    //   [2] toolUse block with original toolUseId and name
    let msgs = body["messages"].as_array().unwrap();
    let assistant = msgs
        .iter()
        .find(|m| m["role"] == "assistant")
        .expect("expected assistant message in Converse body");
    let content = assistant["content"].as_array().unwrap();

    assert_eq!(
        content[0]["reasoningContent"]["reasoningText"]["signature"], "rt_sig_roundtrip_abc123",
        "signature must survive response -> canonical -> request round-trip"
    );
    assert_eq!(
        content[0]["reasoningContent"]["reasoningText"]["text"],
        "I should call get_weather to answer",
        "reasoning text must survive round-trip"
    );
    // The text block precedes the toolUse (strip_text_after_tool_use only
    // removes text AFTER the last toolUse, not before it).
    assert_eq!(
        content[1]["text"], "Let me check the weather.",
        "text block must survive round-trip"
    );
    assert_eq!(
        content[2]["toolUse"]["toolUseId"], "tu_rt_1",
        "toolUseId must survive round-trip"
    );
    assert_eq!(
        content[2]["toolUse"]["name"], "get_weather",
        "tool name must survive round-trip"
    );
}

#[test]
fn converse_drops_every_cache_marker_member_counts_once_and_declares_each() {
    use routectl_core::wire_check::{EditKind, EditSite, Leg, WireTap};
    let mut req: ChatRequest = serde_json::from_value(json!({
        "model": "anthropic.claude-haiku-4-5",
        "max_tokens": 64,
        "cache_control": {"type": "ephemeral", "scope": "global"},
        "system": [{"type": "text", "text": "rules",
                    "cache_control": {"type": "ephemeral", "scope": "global"}}],
        "tools": [{"name": "t", "input_schema": {"type": "object"},
                   "cache_control": {"type": "ephemeral", "ttl": "1h", "scope": "global"}}],
        "messages": [{"role": "user", "content": [{"type": "text", "text": "hi",
            "cache_control": {"type": "ephemeral", "scope": "global"}}]}],
    }))
    .expect("fixture is a canonical request");
    req.routectl_internal.provenance = routectl_core::RequestProvenance::AnthropicIngress;
    let tap = WireTap::default();
    req.routectl_internal.wire_tap = Some(tap.clone());
    let count = || {
        crate::translation_drop_metrics::translation_drop_snapshot()
            .into_iter()
            .find(|e| {
                e.lane == "bedrock-converse" && e.drop_class == "cache_control_members_dropped"
            })
            .map_or(0, |e| e.drop_count)
    };

    let before = count();
    let body = normalize_request(&fake_cfg(), &req).expect("assembles");

    assert_eq!(count() - before, 1);
    assert!(!body.to_string().contains("scope"), "{body}");
    assert_eq!(
        body["additionalModelRequestFields"]["cache_control"],
        json!({"type": "ephemeral"})
    );
    let mut declared: Vec<(EditKind, String)> = tap
        .take_request()
        .edits(Leg::Request)
        .iter()
        .filter(|edit| edit.site() == EditSite::CacheMarkerMemberStrip)
        .map(|edit| (edit.kind(), edit.path().to_string()))
        .collect();
    declared.sort_by(|a, b| a.1.cmp(&b.1));
    let expected: Vec<(EditKind, String)> = [
        "/cache_control/scope",
        "/messages/0/content/0/cache_control/scope",
        "/system/0/cache_control/scope",
        "/tools/0/cache_control/scope",
    ]
    .iter()
    .map(|p| (EditKind::Remove, (*p).to_string()))
    .collect();
    assert_eq!(declared, expected);
}

#[test]
fn converse_counts_no_member_drop_for_a_marker_without_members() {
    let mut req: ChatRequest = serde_json::from_value(json!({
        "model": "anthropic.claude-haiku-4-5",
        "max_tokens": 64,
        "messages": [{"role": "user", "content": [{"type": "text", "text": "hi",
            "cache_control": {"type": "ephemeral"}}]}],
    }))
    .expect("fixture is a canonical request");
    req.routectl_internal.provenance = routectl_core::RequestProvenance::AnthropicIngress;

    crate::translation_drop_metrics::assert_lane_ran_uncounted(
        "bedrock-converse",
        "cache_control_members_dropped",
        || {
            normalize_request(&fake_cfg(), &req).expect("assembles");
        },
    );
}

// ---------------------------------------------------------------------------
// Plain-text prior-turn reasoning
// ---------------------------------------------------------------------------

/// Three assistant turns of plain reasoning are one drop per request on the
/// Converse lane, declared at each client index under the client's keys,
/// and absent from the body.
#[test]
fn plain_text_history_reasoning_counts_once_and_is_declared_on_the_converse_lane() {
    use crate::plaintext_reasoning::test_support as plain;

    // Arrange
    let (req, tap) = plain::tapped(&plain::chat_request_with_plain_reasoning(
        "anthropic.claude-haiku-4-5",
    ));

    // Act
    let before = plain::drop_count(crate::bedrock::converse::LANE);
    let body = normalize_request(&fake_cfg(), &req).expect("converse body assembles");
    let after = plain::drop_count(crate::bedrock::converse::LANE);

    // Assert
    assert_eq!(after - before, 1);
    assert_eq!(
        plain::reasoning_slot_strips(&tap),
        plain::expected_strip_paths()
    );
    let rendered = body.to_string();
    assert!(!rendered.contains(plain::PLAIN_THOUGHT), "{rendered}");
    assert_eq!(body["messages"].as_array().map(Vec::len), Some(7));
}

#[test]
fn signed_history_reasoning_counts_no_plain_text_drop_on_the_converse_lane() {
    use crate::plaintext_reasoning::test_support as plain;

    let req = plain::signed_only_request("anthropic.claude-haiku-4-5");

    let body = crate::translation_drop_metrics::assert_lane_ran_uncounted(
        crate::bedrock::converse::LANE,
        plain::CLASS,
        || normalize_request(&fake_cfg(), &req).expect("converse body assembles"),
    );

    assert!(body.to_string().contains("signed detail"), "{body}");
}

/// Plain reasoning duplicated by a typed detail counts unless Converse
/// sends the detail: an unsigned one is not sent, a signed one is.
#[test]
fn a_plain_value_duplicated_by_an_unsent_detail_counts_on_the_converse_lane() {
    use crate::plaintext_reasoning::test_support as plain;

    plain::assert_duplicate_rows(
        crate::bedrock::converse::LANE,
        "anthropic.claude-haiku-4-5",
        vec![
            (
                "unsigned text",
                vec![plain::unsigned_anthropic_text()],
                false,
            ),
            ("signed text", vec![plain::signed_anthropic_text()], true),
            (
                "signed text holding it only as its summary",
                vec![plain::summary_only(plain::signed_anthropic_text())],
                false,
            ),
        ],
        |req| normalize_request(&fake_cfg(), req).expect("converse body assembles"),
    );
}

// ---------------------------------------------------------------------------
// The Responses reasoning remainder
// ---------------------------------------------------------------------------

/// The Responses reasoning remainder on the Converse lane: a requested
/// summary ships as a summarized display in the field bag beside active
/// thinking, any other control counts once, and the remainder is declared
/// removed on every row without counting as a managed-key conflict.
#[test]
fn responses_reasoning_controls_count_once_and_are_declared_on_the_converse_lane() {
    use crate::responses_reasoning::test_support as remainder;

    remainder::assert_remainder_rows(
        crate::bedrock::converse::LANE,
        "anthropic.claude-haiku-4-5",
        |req| {
            let conflicts_before = converse_policy_count("provider_extra_managed_key_conflict");
            let body = normalize_request(&fake_cfg(), req).expect("converse body assembles");
            let bag = body
                .get("additionalModelRequestFields")
                .cloned()
                .unwrap_or_default();
            assert!(bag.get("reasoning").is_none(), "{bag}");
            assert_eq!(
                converse_policy_count("provider_extra_managed_key_conflict"),
                conflicts_before,
                "{bag}"
            );
            bag.get("thinking").cloned().unwrap_or_default()
        },
    );
}

fn converse_policy_count(class: &str) -> u64 {
    crate::translation_drop_metrics::translation_policy_action_snapshot()
        .into_iter()
        .find(|e| e.lane == crate::bedrock::converse::LANE && e.policy_class == class)
        .map_or(0, |e| e.action_count)
}

/// The Responses reasoning remainder, diffed the way the router diffs a
/// Translation lane: `/reasoning` is explained, an adjacent key the register
/// cannot name is still reported, and the effort drives the bag's thinking.
#[test]
fn the_responses_reasoning_remainder_is_explained_and_an_undeclared_extra_reported_on_converse() {
    use routectl_core::wire_check::{LaneClass, Leg, WireTap, diff};

    // Arrange
    let mut req = crate::responses_reasoning::test_support::responses_request(
        "anthropic.claude-haiku-4-5",
        &json!({"effort": "high", "summary": "auto", "context": "all_turns"}),
        &json!({"zz unknown": 1}),
    );
    let input = req.provider_extras.clone().expect("extras");
    let tap = WireTap::default();
    req.routectl_internal.wire_tap = Some(tap.clone());

    // Act
    let body = normalize_request(&fake_cfg(), &req).expect("converse body assembles");
    let edits = tap.take_request().edits(Leg::Request).to_vec();
    let findings: Vec<String> = diff(&input, &body, LaneClass::Translation, &edits)
        .findings
        .iter()
        .map(|f| f.path.as_str().to_string())
        .collect();

    // Assert
    assert_eq!(findings, vec!["/*"]);
    let bag = &body["additionalModelRequestFields"];
    assert_eq!(bag["thinking"]["display"], "summarized", "{bag}");
    assert_eq!(bag["thinking"]["type"], "adaptive", "{bag}");
    assert_eq!(bag["output_config"]["effort"], "high", "{bag}");
}
