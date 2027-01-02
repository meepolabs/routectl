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
    flagged_tool_result_turn(content, None)
}

/// [`tool_result_turn`] with the client's `is_error` as given.
fn flagged_tool_result_turn(content: Value, is_error: Option<bool>) -> Message {
    user_parts(vec![ContentPart::Known(KnownContentPart::ToolResult {
        tool_use_id: "toolu_read".into(),
        content,
        is_error,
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

/// A whole-string tool result is the text the tool wrote: it ships as that
/// text even when it is a data URI, and nothing is counted. A block whose
/// `inlineData` / `inline_data` holds no bytes keeps reaching the model as
/// its JSON text. An uppercase base64 marker is still media.
#[test]
fn string_results_and_byte_free_inline_data_stay_text_while_an_uppercase_marker_drops() {
    let b64 = png_base64();
    let uri = format!("data:image/png;base64,{b64}");
    let byte_free = json!({"type": "search_result", "inlineData": null, "inline_data": {}});
    let rows: Vec<(&str, Value, Value, u64)> = vec![
        ("whole string data uri", json!(uri), json!(uri), 0),
        (
            "unmodeled block with null and empty inline data",
            json!([{"type": "text", "text": "\u{e9}t\u{e9}"}, byte_free]),
            json!([
                {"type": "input_text", "text": "\u{e9}t\u{e9}"},
                {"type": "input_text", "text": byte_free.to_string()},
            ]),
            0,
        ),
        (
            "uppercase scheme and base64 marker",
            json!([{"type": "future_media", "payload": format!("DATA:image/png;BASE64,{b64}")}]),
            json!([{"type": "input_text", "text": MEDIA_OMITTED_PLACEHOLDER}]),
            1,
        ),
        (
            "data uri string element beside non-ascii text",
            json!(["\u{4e2d}\u{6587}", uri]),
            json!([
                {"type": "input_text", "text": "\u{4e2d}\u{6587}"},
                {"type": "input_text", "text": MEDIA_OMITTED_PLACEHOLDER},
            ]),
            1,
        ),
    ];
    for (name, content, expected, expected_delta) in rows {
        // Arrange
        let req = tool_result_request(content);
        let before = responses_drop_count("tool_result_part_unsupported");

        // Act
        let wire = translate_to_json(&cfg(), &req);
        let after = responses_drop_count("tool_result_part_unsupported");

        // Assert
        assert_eq!(wire["input"][1]["output"], expected, "{name}: {wire}");
        assert_eq!(after - before, expected_delta, "{name}");
        if expected_delta == 1 {
            assert!(strings_holding(&wire, &b64).is_empty(), "{name}: {wire}");
        }
    }
}

/// This wire has no error flag, so a failed result says so in its output:
/// a flat string gains a prefix, typed items gain a leading text item. A
/// result that did not fail ships exactly as it does with no flag.
#[test]
fn a_failed_tool_result_is_marked_in_its_output_on_every_auth_lane() {
    let image =
        json!({"type": "image", "source": {"type": "url", "url": "https://example.com/a.png"}});
    let pdf =
        json!({"type": "document", "source": {"type": "url", "url": "https://example.com/a.pdf"}});
    let input_image = json!({"type": "input_image", "image_url": "https://example.com/a.png"});
    let text = |text: &str| json!({"type": "input_text", "text": text});
    for (lane, config) in every_auth_lane() {
        let ships_files = lane != "bedrock-mantle";
        // (body kind, content, output when it succeeded, output when it failed)
        let rows = [
            (
                "string",
                json!("caf\u{e9} closed"),
                json!("caf\u{e9} closed"),
                json!("Error: caf\u{e9} closed"),
            ),
            ("empty string", json!(""), json!(""), json!("Error: ")),
            ("empty array", json!([]), json!(""), json!("Error: ")),
            ("null", json!(null), json!("null"), json!("Error: null")),
            (
                "object",
                json!({"code": 2}),
                json!(r#"{"code":2}"#),
                json!(r#"Error: {"code":2}"#),
            ),
            (
                "text blocks",
                json!([{"type": "text", "text": "one"}, {"type": "text", "text": "two"}]),
                json!("one\ntwo"),
                json!("Error: one\ntwo"),
            ),
            (
                "text and image",
                json!([{"type": "text", "text": "shot"}, image]),
                json!([text("shot"), input_image]),
                json!([text("Error: "), text("shot"), input_image]),
            ),
            (
                "bare media object",
                json!({"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "AAAA"}}),
                json!([{"type": "input_image", "image_url": "data:image/png;base64,AAAA"}]),
                json!([text("Error: "), {"type": "input_image", "image_url": "data:image/png;base64,AAAA"}]),
            ),
            (
                "file, which one lane drops",
                json!([pdf]),
                if ships_files {
                    json!([{"type": "input_file", "file_url": "https://example.com/a.pdf"}])
                } else {
                    json!("")
                },
                if ships_files {
                    json!([text("Error: "), {"type": "input_file", "file_url": "https://example.com/a.pdf"}])
                } else {
                    json!("Error: ")
                },
            ),
            (
                "image source every lane drops",
                json!([{"type": "image", "source": {"type": "future", "ref": "x"}}]),
                json!(""),
                json!("Error: "),
            ),
        ];
        for (kind, content, succeeded, failed) in rows {
            // Arrange
            let body = |is_error| {
                let turn = flagged_tool_result_turn(content.clone(), is_error);
                translate_to_json(&config, &req_with(vec![user_text("run it"), turn]))
            };

            // Act
            let unflagged = body(None);
            let flagged_ok = body(Some(false));
            let mut flagged_failed = body(Some(true));

            // Assert
            assert_eq!(unflagged["input"][1]["output"], succeeded, "{lane}: {kind}");
            assert_eq!(flagged_ok, unflagged, "{lane}: {kind}");
            assert_eq!(
                flagged_failed["input"][1]["output"], failed,
                "{lane}: {kind}"
            );
            // Assert: the mark is the only difference in the whole body.
            flagged_failed["input"][1]["output"] = succeeded;
            assert_eq!(flagged_failed, unflagged, "{lane}: {kind}");
        }
    }
}
