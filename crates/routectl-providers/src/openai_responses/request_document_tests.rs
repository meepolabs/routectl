// Document parts on the Responses egress: each source kind as an
// `input_file` on a user turn and in a tool output, the counted drops for
// what no Responses member carries, and a native Responses `input_file`
// forwarded from a Responses client. `include!`d into `request_tests.rs`
// after `request_tool_output_tests.rs`, whose `file_part` and
// `native_input_file_part` helpers these tests read; all top-level imports
// live in `request_tests.rs`, so do not add `use` lines here.

fn document_part(source: Value, title: Option<&str>, citations: Option<Value>) -> ContentPart {
    ContentPart::Known(KnownContentPart::Document {
        source,
        title: title.map(str::to_owned),
        citations,
        cache_control: None,
        extras: serde_json::Map::new(),
    })
}

/// One row per source shape: the document's source and title, and the
/// exact `input_file` it must become.
fn document_rows() -> Vec<(&'static str, Value, Option<&'static str>, Value)> {
    vec![
        (
            "base64 pdf, titled",
            json!({"type": "base64", "media_type": "application/pdf", "data": "JVBERi0x"}),
            Some("spec.pdf"),
            json!({
                "type": "input_file",
                "file_data": "data:application/pdf;base64,JVBERi0x",
                "filename": "spec.pdf"
            }),
        ),
        (
            "base64 pdf, untitled",
            json!({"type": "base64", "media_type": "application/pdf", "data": "JVBERi0x"}),
            None,
            json!({
                "type": "input_file",
                "file_data": "data:application/pdf;base64,JVBERi0x",
                "filename": "document.pdf"
            }),
        ),
        (
            "base64 of an unmapped media type, untitled",
            json!({"type": "base64", "media_type": "application/msword", "data": "0M8R"}),
            None,
            json!({
                "type": "input_file",
                "file_data": "data:application/msword;base64,0M8R",
                "filename": "document"
            }),
        ),
        (
            "text, titled",
            json!({"type": "text", "media_type": "text/plain", "data": "codes: OTTER-17"}),
            Some("codes"),
            json!({
                "type": "input_file",
                "file_data": "data:text/plain;base64,Y29kZXM6IE9UVEVSLTE3",
                "filename": "codes"
            }),
        ),
        (
            "text, untitled",
            json!({"type": "text", "media_type": "text/plain", "data": "codes: OTTER-17"}),
            None,
            json!({
                "type": "input_file",
                "file_data": "data:text/plain;base64,Y29kZXM6IE9UVEVSLTE3",
                "filename": "document.txt"
            }),
        ),
        (
            "text, empty",
            json!({"type": "text", "media_type": "text/plain", "data": ""}),
            None,
            json!({
                "type": "input_file",
                "file_data": "data:text/plain;base64,",
                "filename": "document.txt"
            }),
        ),
        (
            "content blocks, titled",
            json!({"type": "content", "content": [
                {"type": "text", "text": "alpha"},
                {"type": "text", "text": "beta"}
            ]}),
            Some("notes"),
            json!({
                "type": "input_file",
                "file_data": "data:text/plain;base64,YWxwaGEKYmV0YQ==",
                "filename": "notes"
            }),
        ),
        (
            "content string, untitled",
            json!({"type": "content", "content": "alpha\nbeta"}),
            None,
            json!({
                "type": "input_file",
                "file_data": "data:text/plain;base64,YWxwaGEKYmV0YQ==",
                "filename": "document.txt"
            }),
        ),
        (
            "url, titled",
            json!({"type": "url", "url": "https://example.com/report.pdf"}),
            Some("report.pdf"),
            json!({
                "type": "input_file",
                "file_url": "https://example.com/report.pdf",
                "filename": "report.pdf"
            }),
        ),
        (
            "url, untitled",
            json!({"type": "url", "url": "https://example.com/report.pdf"}),
            None,
            json!({"type": "input_file", "file_url": "https://example.com/report.pdf"}),
        ),
    ]
}

#[test]
fn a_user_document_ships_as_input_file_for_every_source_kind() {
    for (row, source, title, expected) in document_rows() {
        for (lane, cfg) in [("chatgpt-oauth", cfg()), ("api-key", cfg_api_key())] {
            // Arrange
            let req = req_with(vec![user_parts(vec![
                text_part("what is the code?"),
                document_part(source.clone(), title, None),
            ])]);

            // Act
            let v = translate_to_json(&cfg, &req);

            // Assert
            assert_eq!(
                v["input"][0]["content"],
                json!([{"type": "input_text", "text": "what is the code?"}, expected]),
                "{row} / {lane}"
            );
        }
    }
}

#[test]
fn a_tool_result_document_ships_as_input_file_for_every_source_kind() {
    for (row, source, title, expected) in document_rows() {
        // Arrange
        let parts = vec![text_part("attached"), document_part(source, title, None)];
        let req = req_with(vec![
            user_text("read it"),
            tool_message_parts("call_doc", parts),
        ]);

        // Act
        let before = responses_drop_count("tool_result_part_unsupported");
        let v = translate_to_json(&cfg(), &req);
        let after = responses_drop_count("tool_result_part_unsupported");

        // Assert
        assert_eq!(
            v["input"][1]["output"],
            json!([{"type": "input_text", "text": "attached"}, expected]),
            "{row}"
        );
        assert_eq!(after - before, 0, "{row}: a translated document is no drop");
    }
}

#[test]
fn a_user_document_on_the_mantle_lane_ships_inline_and_refuses_a_url_source() {
    // Arrange
    let inline = req_with(vec![user_parts(vec![document_part(
        json!({"type": "base64", "media_type": "application/pdf", "data": "JVBERi0x"}),
        None,
        None,
    )])]);
    let url = req_with(vec![user_parts(vec![document_part(
        json!({"type": "url", "url": "https://example.test/a.pdf"}),
        None,
        None,
    )])]);

    // Act
    let v = translate_to_json(&cfg_bedrock_mantle(), &inline);
    let err = translate(&cfg_bedrock_mantle(), &url).expect_err("mantle forwards no file url");

    // Assert
    assert_eq!(
        v["input"][0]["content"],
        json!([{
            "type": "input_file",
            "file_data": "data:application/pdf;base64,JVBERi0x",
            "filename": "document.pdf"
        }])
    );
    assert_eq!(err.refusal_reason(), Some(RefusalReason::Unrepresentable));
    let msg = err.to_string();
    assert!(msg.contains("url source"), "message was: {msg}");
    assert!(!msg.contains("example.test"), "echoes the url: {msg}");
}

#[test]
fn a_tool_result_document_on_the_mantle_lane_drops_and_counts() {
    // Arrange: Mantle has no evidence it accepts files in a tool output.
    let parts = vec![
        text_part("kept"),
        document_part(
            json!({"type": "text", "media_type": "text/plain", "data": "marker-doc"}),
            None,
            None,
        ),
    ];
    let req = req_with(vec![user_text("read"), tool_message_parts("call_m", parts)]);

    // Act
    let before = responses_drop_count("tool_result_part_unsupported");
    let v = translate_to_json(&cfg_bedrock_mantle(), &req);
    let after = responses_drop_count("tool_result_part_unsupported");

    // Assert
    assert_eq!(
        v["input"][1]["output"],
        json!([{"type": "input_text", "text": "kept"}])
    );
    assert_eq!(after - before, 1);
}

#[test]
fn a_document_whose_payload_is_not_a_string_is_refused_as_unrepresentable() {
    let rows = [
        (
            "base64 data",
            json!({"type": "base64", "media_type": "application/pdf", "data": 7}),
        ),
        ("text data", json!({"type": "text", "data": ["x"]})),
        ("url", json!({"type": "url", "url": {"href": "x"}})),
        ("content", json!({"type": "content", "content": 3})),
    ];
    for (row, source) in rows {
        // Arrange
        let req = req_with(vec![user_parts(vec![document_part(source, None, None)])]);

        // Act
        let err = translate(&cfg(), &req).expect_err("no slot holds a non-string payload");

        // Assert
        assert_eq!(
            err.refusal_reason(),
            Some(RefusalReason::Unrepresentable),
            "{row}"
        );
        assert!(
            err.to_string()
                .contains("document content part on a user message"),
            "{row}: {err}"
        );
    }
}

#[test]
fn document_with_an_unknown_source_kind_drops_from_the_wire_and_counts() {
    // Arrange: two unknown-kind documents, one on the user turn and one in
    // a tool result, beside sibling text; one drop event for the request.
    let unknown = || {
        document_part(
            json!({"type": "s3", "bucket": "marker-bucket", "key": "a.pdf"}),
            None,
            None,
        )
    };
    let req = req_with(vec![
        user_parts(vec![text_part("hi"), unknown()]),
        tool_message_parts("call_u", vec![text_part("kept"), unknown()]),
    ]);

    // Act
    let before = responses_drop_count("document_source_unrepresentable");
    let (wire, events) = translate_capturing(&cfg(), &req);
    let after = responses_drop_count("document_source_unrepresentable");

    // Assert
    assert_eq!(
        wire["input"][0]["content"],
        json!([{"type": "input_text", "text": "hi"}])
    );
    assert_eq!(
        wire["input"][1]["output"],
        json!([{"type": "input_text", "text": "kept"}])
    );
    assert!(!wire.to_string().contains("marker-bucket"), "{wire}");
    let warns: Vec<_> = events
        .iter()
        .filter(|e| {
            e.message == "dropping document part with unknown source kind on Responses egress"
        })
        .collect();
    assert_eq!(warns.len(), 2, "{events:?}");
    assert!(warns.iter().all(|e| e.level == tracing::Level::WARN));
    assert_eq!(after - before, 1);
}

#[test]
fn a_content_source_drops_its_non_text_blocks_and_counts_once() {
    // Arrange: an image inside a content source beside two text blocks.
    let source = json!({"type": "content", "content": [
        {"type": "text", "text": "alpha"},
        {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "marker-img"}},
        {"type": "text", "text": "beta"}
    ]});
    let req = req_with(vec![user_parts(vec![document_part(
        source,
        Some("notes"),
        None,
    )])]);

    // Act
    let before = responses_drop_count("document_content_block_unsupported");
    let (wire, removes) = translate_declaring_strips(&cfg(), &req);
    let after = responses_drop_count("document_content_block_unsupported");

    // Assert
    assert_eq!(
        wire["input"][0]["content"],
        json!([{
            "type": "input_file",
            "file_data": "data:text/plain;base64,YWxwaGEKYmV0YQ==",
            "filename": "notes"
        }])
    );
    assert!(!wire.to_string().contains("marker-img"), "{wire}");
    assert_eq!(after - before, 1);
    assert!(
        removes.contains(&"/messages/*/content/*/source/content/*".to_owned()),
        "{removes:?}"
    );
}

#[test]
fn document_citations_request_drops_and_counts_once() {
    let rows: [(&str, Option<Value>, bool); 4] = [
        ("enabled", Some(json!({"enabled": true})), true),
        ("unrecognized value", Some(json!("yes")), true),
        ("disabled", Some(json!({"enabled": false})), false),
        ("absent", None, false),
    ];
    for (row, citations, counted) in rows {
        // Arrange: two documents carrying the same citations value.
        let doc = || {
            document_part(
                json!({"type": "text", "data": "codes: OTTER-17"}),
                Some("codes"),
                citations.clone(),
            )
        };
        let req = req_with(vec![user_parts(vec![doc(), doc()])]);

        // Act
        let before = responses_drop_count("document_citations_unsupported");
        let (wire, removes) = translate_declaring_strips(&cfg(), &req);
        let delta = responses_drop_count("document_citations_unsupported") - before;

        // Assert: the document ships either way; the request counts once.
        let content = wire["input"][0]["content"].as_array().expect("content");
        assert_eq!(content.len(), 2, "{row}: {wire}");
        assert!(content.iter().all(|c| c["type"] == "input_file"), "{row}");
        assert!(!wire.to_string().contains("citations"), "{row}: {wire}");
        assert_eq!(delta, u64::from(counted), "{row}");
        assert_eq!(
            removes.contains(&"/messages/*/content/*/citations".to_owned()),
            counted,
            "{row}: {removes:?}"
        );
    }
}

#[test]
fn a_document_context_member_is_withheld_as_a_foreign_carried_member() {
    // Arrange: the Anthropic ingress keeps `context` on the part's carrier.
    let mut extras = serde_json::Map::new();
    extras.insert("context".into(), json!("marker-context"));
    let part = ContentPart::Known(KnownContentPart::Document {
        source: json!({"type": "text", "data": "codes: OTTER-17"}),
        title: Some("codes".into()),
        citations: None,
        cache_control: None,
        extras,
    });
    let mut req = req_with(vec![user_parts(vec![part])]);
    req.routectl_internal.provenance = routectl_core::RequestProvenance::AnthropicIngress;

    // Act
    let before = responses_drop_count("foreign_dialect_extra");
    let v = translate_to_json(&cfg_api_key(), &req);
    let after = responses_drop_count("foreign_dialect_extra");

    // Assert
    assert_eq!(
        v["input"][0]["content"],
        json!([{
            "type": "input_file",
            "file_data": "data:text/plain;base64,Y29kZXM6IE9UVEVSLTE3",
            "filename": "codes"
        }])
    );
    assert_eq!(after - before, 1);
}

#[test]
fn a_native_user_input_file_from_a_responses_client_forwards_as_written() {
    for (lane, cfg) in [("chatgpt-oauth", cfg()), ("api-key", cfg_api_key())] {
        // Arrange
        let block = json!({
            "file_data": "data:application/pdf;base64,JVBERi0x",
            "filename": "spec.pdf"
        });
        let mut req = req_with(vec![user_parts(vec![
            text_part("read it"),
            native_input_file_part(block),
        ])]);
        req.routectl_internal.provenance = routectl_core::RequestProvenance::ResponsesIngress;

        // Act
        let before = responses_drop_count("content_part_unrepresentable");
        let v = translate_to_json(&cfg, &req);
        let after = responses_drop_count("content_part_unrepresentable");

        // Assert
        assert_eq!(
            v["input"][0]["content"],
            json!([
                {"type": "input_text", "text": "read it"},
                {
                    "type": "input_file",
                    "file_data": "data:application/pdf;base64,JVBERi0x",
                    "filename": "spec.pdf"
                }
            ]),
            "{lane}"
        );
        assert_eq!(after - before, 0, "{lane}");
    }
}
