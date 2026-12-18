// Tool-result media on the Gemini egress: `functionResponse.response` is
// structured data the model reads as text, so an image or file in a tool
// result is dropped with its counted record and a short placeholder,
// never sent as base64 text. Both carriers: the Anthropic-shape
// `tool_result` part and the canonical `Role::Tool` turn.
//
// `include!`d into the `tests` module of `request.rs` after
// `request_drop_counter_tests.rs`, whose helpers it uses; imports live there.

fn tool_media_request(messages: Vec<Message>) -> ChatRequest {
    ChatRequest {
        model: "gemini-2.5-pro".into(),
        messages: messages.into(),
        ..Default::default()
    }
}

fn anthropic_tool_result_turn(content: Value) -> Message {
    user_with_parts(vec![ContentPart::Known(KnownContentPart::ToolResult {
        tool_use_id: "toolu_read".into(),
        content,
        is_error: None,
        cache_control: None,
        extras: serde_json::Map::new(),
    })])
}

fn canonical_tool_turn(parts: Vec<ContentPart>) -> Message {
    Message {
        role: Role::Tool,
        content: MessageContent::Parts(parts),
        refusal: None,
        reasoning: None,
        reasoning_details: Vec::new(),
        name: Some("read".into()),
        tool_call_id: Some("toolu_read".into()),
        tool_calls: None,
        extras: serde_json::Map::new(),
    }
}

fn text_content_part(text: &str) -> ContentPart {
    ContentPart::Known(KnownContentPart::Text {
        text: text.into(),
        citations: None,
        cache_control: None,
        extras: serde_json::Map::new(),
    })
}

#[test]
fn tool_result_media_drops_with_a_placeholder_and_one_count() {
    let b64 = crate::tool_result_blocks::fixture::png_base64();
    let image_block = json!({"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": b64}});
    let rows: Vec<(&str, Message)> = vec![
        (
            "anthropic tool_result array",
            anthropic_tool_result_turn(json!([{"type": "text", "text": "anchor"}, image_block])),
        ),
        (
            "anthropic tool_result bare image object",
            anthropic_tool_result_turn(image_block.clone()),
        ),
        (
            "canonical tool turn image part",
            canonical_tool_turn(vec![
                text_content_part("anchor"),
                ContentPart::Known(KnownContentPart::Image {
                    source: image_block["source"].clone(),
                    cache_control: None,
                    extras: serde_json::Map::new(),
                }),
            ]),
        ),
        (
            "canonical tool turn image_url data uri",
            canonical_tool_turn(vec![
                text_content_part("anchor"),
                ContentPart::Known(KnownContentPart::ImageUrl {
                    image_url: json!({"url": format!("data:image/png;base64,{b64}")}),
                    cache_control: None,
                    extras: serde_json::Map::new(),
                }),
            ]),
        ),
    ];
    for (name, message) in rows {
        // Arrange
        let req = tool_media_request(vec![message]);
        let before = gemini_drop_count("tool_result_media_unrepresentable");

        // Act
        let mut body = Value::Null;
        let events = routectl_testkit::capture_events(|| body = wire_body(&req));
        let after = gemini_drop_count("tool_result_media_unrepresentable");

        // Assert 1: the bytes are absent from every string in the body.
        let wire = rendered(&body);
        assert!(
            crate::tool_result_blocks::fixture::strings_holding(&body, &b64).is_empty(),
            "{name}: bytes reached the wire"
        );
        // Assert 2: the placeholder keeps the media's position.
        assert!(
            wire.contains(crate::tool_result_blocks::MEDIA_OMITTED_PLACEHOLDER),
            "{name}: {wire}"
        );
        // Assert 3: one WARN, without payload bytes.
        assert!(
            events.iter().any(|e| e.level == tracing::Level::WARN
                && e.message.contains("dropping tool result media")),
            "{name}: {events:?}"
        );
        assert!(
            !format!("{events:?}").contains(&b64[..64]),
            "{name}: payload in a log"
        );
        assert_eq!(after - before, 1, "{name}: one count for the request");
    }
}

/// POSITIVE CONTROL: a tool result with no media reaches the
/// `functionResponse` as before (the sibling text in the array survives and
/// nothing is counted), and a url image reference carries no bytes and
/// stays.
#[test]
fn tool_result_without_inline_media_is_unchanged_and_not_counted() {
    // Arrange
    let content = json!([
        {"type": "text", "text": "kept-text"},
        {"type": "image", "source": {"type": "url", "url": "https://example.com/kept.png"}},
    ]);
    let req = tool_media_request(vec![
        anthropic_tool_result_turn(content.clone()),
        canonical_tool_turn(vec![text_content_part("kept-tool-turn")]),
    ]);
    let before = gemini_drop_count("tool_result_media_unrepresentable");

    // Act
    let body = wire_body(&req);
    let after = gemini_drop_count("tool_result_media_unrepresentable");

    // Assert
    let wire = rendered(&body);
    assert!(
        wire.contains("kept-text") && wire.contains("example.com/kept.png"),
        "{wire}"
    );
    assert!(wire.contains("kept-tool-turn"), "{wire}");
    assert!(!wire.contains(crate::tool_result_blocks::MEDIA_OMITTED_PLACEHOLDER));
    assert_eq!(after - before, 0);
}

/// A whole-string tool result is the text the tool wrote: it reaches the
/// `functionResponse` as that text even when it is a data URI, as on every
/// other lane, and nothing is counted. An unmodeled block whose `inlineData`
/// / `inline_data` holds no bytes is kept. An uppercase base64 marker is still
/// media.
#[test]
fn string_results_and_byte_free_inline_data_stay_while_an_uppercase_marker_drops() {
    let b64 = crate::tool_result_blocks::fixture::png_base64();
    let uri = format!("data:image/png;base64,{b64}");
    let byte_free = json!({"type": "search_result", "inlineData": null, "inline_data": {}});
    let placeholder = crate::tool_result_blocks::MEDIA_OMITTED_PLACEHOLDER;
    let rows: Vec<(&str, Value, Value, u64)> = vec![
        ("whole string data uri", json!(uri), json!(uri), 0),
        (
            "unmodeled block with null and empty inline data",
            json!([byte_free]),
            json!([byte_free]),
            0,
        ),
        (
            "uppercase scheme and base64 marker",
            json!([{"type": "future_media", "payload": format!("DATA:image/png;BASE64,{b64}")}]),
            json!([{"type": "text", "text": placeholder}]),
            1,
        ),
    ];
    for (name, content, expected, expected_delta) in rows {
        // Arrange
        let req = tool_media_request(vec![anthropic_tool_result_turn(content)]);
        let before = gemini_drop_count("tool_result_media_unrepresentable");

        // Act
        let body = wire_body(&req);
        let after = gemini_drop_count("tool_result_media_unrepresentable");

        // Assert
        let responses: Vec<&Value> = body["contents"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|c| c["parts"].as_array().into_iter().flatten())
            .filter_map(|p| p.get("functionResponse"))
            .collect();
        assert_eq!(responses.len(), 1, "{name}: {body}");
        let response = &responses[0]["response"];
        let carried = response.get("content").unwrap_or(response);
        assert_eq!(carried, &expected, "{name}: {body}");
        assert_eq!(after - before, expected_delta, "{name}");
    }
}
