// An Anthropic-shape `tool_result` part (the Claude Code Read of an image
// file) on the Responses egress: the image ships as a typed `input_image`
// item, and no base64 payload ever rides in a text field.
//
// `include!`d into `request_tests.rs`; all top-level imports live there, so
// do not add `use` lines here.

use crate::tool_result_blocks::MEDIA_OMITTED_PLACEHOLDER;
use crate::tool_result_blocks::fixture::{png_base64, strings_holding};

/// A user turn whose only part is one Anthropic-shape `tool_result`.
fn tool_result_turn(content: Value) -> Message {
    user_parts(vec![ContentPart::Known(KnownContentPart::ToolResult {
        tool_use_id: "toolu_read".into(),
        content,
        is_error: None,
        cache_control: None,
        extras: serde_json::Map::new(),
    })])
}

fn png_image_block(b64: &str) -> Value {
    json!({
        "type": "image",
        "source": {"type": "base64", "media_type": "image/png", "data": b64}
    })
}

fn tool_result_request(content: Value) -> ChatRequest {
    req_with(vec![
        user_text("read the screenshot"),
        tool_result_turn(content),
    ])
}

/// Every auth surface of this egress, each with its own body shape.
fn every_auth_lane() -> [(&'static str, OpenAiResponsesConfig); 3] {
    [
        ("chatgpt-oauth", cfg()),
        ("bedrock-mantle", cfg_bedrock_mantle()),
        ("api-key", cfg_api_key()),
    ]
}

#[test]
fn a_claude_shape_tool_result_image_ships_as_input_image_on_every_auth_lane() {
    let b64 = png_base64();
    for (lane, config) in every_auth_lane() {
        // Arrange
        let req = tool_result_request(json!([
            {"type": "text", "text": "Read image (37KB)"},
            png_image_block(&b64),
        ]));

        // Act
        let wire = translate_to_json(&config, &req);

        // Assert: the output is typed items, the image as `input_image`.
        let data_url = format!("data:image/png;base64,{b64}");
        assert_eq!(
            wire["input"][1]["output"],
            json!([
                {"type": "input_text", "text": "Read image (37KB)"},
                {"type": "input_image", "image_url": data_url},
            ]),
            "{lane}"
        );
        // Assert: the payload sits in that one media slot and nowhere else.
        let holders = strings_holding(&wire, &b64);
        assert_eq!(
            holders,
            vec![("image_url".to_string(), data_url.as_str())],
            "{lane}: base64 must appear only in the input_image item"
        );
    }
}

#[test]
fn a_claude_shape_tool_result_of_text_blocks_still_collapses_to_a_string() {
    // Arrange
    let req = tool_result_request(json!([
        {"type": "text", "text": "one"},
        {"type": "text", "text": "two"},
    ]));

    // Act
    let wire = translate_to_json(&cfg(), &req);

    // Assert
    assert_eq!(wire["input"][1]["output"], json!("one\ntwo"));
}

#[test]
fn a_tool_reference_block_becomes_text_beside_an_image() {
    // Arrange
    let b64 = png_base64();
    let req = tool_result_request(json!([
        {"type": "tool_reference", "tool_name": "mcp__browser__screenshot"},
        png_image_block(&b64),
    ]));

    // Act
    let before = responses_drop_count("tool_result_part_unsupported");
    let wire = translate_to_json(&cfg_bedrock_mantle(), &req);
    let after = responses_drop_count("tool_result_part_unsupported");

    // Assert
    let output = &wire["input"][1]["output"];
    assert_eq!(
        output[0],
        json!({"type": "input_text", "text": "Tool reference: mcp__browser__screenshot"})
    );
    assert_eq!(output[1]["type"], "input_image");
    assert_eq!(after - before, 0, "nothing was dropped");
}

#[test]
fn an_unmodeled_block_without_media_reaches_the_model_as_input_text() {
    // Arrange
    let search_result = json!({
        "type": "search_result",
        "source": "https://example.com/guide",
        "title": "Guide",
        "content": [{"type": "text", "text": "marker-search-body"}],
    });
    let req = tool_result_request(json!([{"type": "text", "text": "found"}, search_result]));

    // Act
    let before = responses_drop_count("tool_result_part_unsupported");
    let wire = translate_to_json(&cfg(), &req);
    let after = responses_drop_count("tool_result_part_unsupported");

    // Assert: the block rides as its JSON text in its own input_text item.
    let output = &wire["input"][1]["output"];
    assert_eq!(output[0], json!({"type": "input_text", "text": "found"}));
    assert_eq!(output[1]["type"], "input_text");
    let text = output[1]["text"].as_str().expect("a text member");
    assert!(
        text.contains("search_result") && text.contains("marker-search-body"),
        "{text}"
    );
    assert_eq!(after - before, 0, "nothing was dropped");
}

#[test]
fn an_unmodeled_block_holding_media_drops_with_a_placeholder_and_one_count() {
    // Arrange: an image nested inside a block no egress models.
    let b64 = png_base64();
    let req = tool_result_request(json!([
        {"type": "text", "text": "kept"},
        {"type": "search_result", "content": [png_image_block(&b64)]},
        {"type": "future_media", "payload": format!("data:image/png;base64,{b64}")},
    ]));

    // Act
    let before = responses_drop_count("tool_result_part_unsupported");
    let (wire, events) = translate_capturing(&cfg(), &req);
    let after = responses_drop_count("tool_result_part_unsupported");

    // Assert 1: the payload is absent from every string in the body.
    assert!(strings_holding(&wire, &b64).is_empty(), "{wire}");
    // Assert 2: the text survives and each dropped block leaves a placeholder.
    let placeholder = json!({"type": "input_text", "text": MEDIA_OMITTED_PLACEHOLDER});
    assert_eq!(
        wire["input"][1]["output"],
        json!([{"type": "input_text", "text": "kept"}, placeholder, placeholder])
    );
    // Assert 3: one WARN per dropped block, none carrying the payload.
    let drops: Vec<_> = events
        .iter()
        .filter(|e| e.message.contains("dropping unsupported tool result part"))
        .collect();
    assert_eq!(drops.len(), 2, "{events:?}");
    assert!(drops.iter().all(|e| e.level == tracing::Level::WARN));
    assert!(
        !format!("{events:?}").contains(&b64[..64]),
        "no log may carry payload bytes"
    );
    // Assert 4: two dropped blocks are one drop event for the request.
    assert_eq!(after - before, 1);
}

#[test]
fn a_bare_object_tool_result_keeps_its_json_text_unless_it_holds_media() {
    // Arrange
    let b64 = png_base64();
    let plain = tool_result_request(json!({"result": 42}));
    let image = tool_result_request(png_image_block(&b64));

    // Act
    let plain_wire = translate_to_json(&cfg(), &plain);
    let image_wire = translate_to_json(&cfg(), &image);

    // Assert: a plain object is unchanged JSON text; an image is typed.
    assert_eq!(plain_wire["input"][1]["output"], json!(r#"{"result":42}"#));
    assert_eq!(image_wire["input"][1]["output"][0]["type"], "input_image");
    assert_eq!(
        strings_holding(&image_wire, &b64)
            .into_iter()
            .map(|(key, _)| key)
            .collect::<Vec<_>>(),
        vec!["image_url".to_string()]
    );
}

#[test]
fn a_document_in_a_claude_shape_tool_result_on_mantle_drops_with_a_placeholder() {
    // Arrange: Mantle has no `input_file` slot in a tool output.
    let b64 = png_base64();
    let req = tool_result_request(json!([{
        "type": "document",
        "source": {"type": "base64", "media_type": "application/pdf", "data": b64},
    }]));

    // Act
    let mantle = translate_to_json(&cfg_bedrock_mantle(), &req);
    let oauth = translate_to_json(&cfg(), &req);

    // Assert: Mantle leaves the placeholder only; another lane ships a file.
    assert_eq!(
        mantle["input"][1]["output"],
        json!([{"type": "input_text", "text": MEDIA_OMITTED_PLACEHOLDER}])
    );
    assert!(strings_holding(&mantle, &b64).is_empty(), "{mantle}");
    assert_eq!(oauth["input"][1]["output"][0]["type"], "input_file");
}
