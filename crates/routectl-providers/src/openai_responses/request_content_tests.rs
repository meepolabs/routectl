// Per-part content coverage: user image parts, user file parts, tool results
// carrying image parts, and the client_metadata passthrough. `include!`d into
// `request_tests.rs`; all top-level imports live there, so do not add `use`
// lines here.

// ---------------------------------------------------------------------------
// user image content
// ---------------------------------------------------------------------------

#[test]
fn user_image_base64_translates_to_input_image_data_url() {
    // Arrange: user turn containing a base64 PNG image.
    let req = req_with(vec![user_image_base64("image/png", "AAAA")]);

    // Act
    let v = translate_to_json(&cfg(), &req);

    // Assert: content block becomes {type:"input_image",
    // image_url:"data:image/png;base64,AAAA"}.
    let content = &v["input"][0]["content"][0];
    assert_eq!(content["type"], "input_image");
    assert_eq!(content["image_url"], "data:image/png;base64,AAAA");
    // detail is absent (None -> omitted).
    assert!(content.get("detail").is_none());
}

#[test]
fn user_image_url_translates_to_input_image_url() {
    // Arrange: user turn carrying an https URL image source.
    let req = req_with(vec![user_image_url("https://example.com/cat.jpg")]);

    // Act
    let v = translate_to_json(&cfg(), &req);

    // Assert
    let content = &v["input"][0]["content"][0];
    assert_eq!(content["type"], "input_image");
    assert_eq!(content["image_url"], "https://example.com/cat.jpg");
}

#[test]
fn user_image_unknown_source_kind_warns_and_drops() {
    // Arrange: source.type is an unsupported kind (forward-compat
    // extension). The part should be dropped; the message item should
    // still be emitted but with no content blocks (empty -> skipped).
    let msg = Message {
        refusal: None,
        role: Role::User,
        content: MessageContent::Parts(vec![ContentPart::Known(KnownContentPart::Image {
            source: json!({"type": "s3", "bucket": "my-bucket", "key": "img.png"}),
            cache_control: None,
            extras: serde_json::Map::new(),
        })]),
        reasoning: None,
        reasoning_details: Vec::new(),
        name: None,
        tool_call_id: None,
        tool_calls: None,
        extras: serde_json::Map::new(),
    };
    let req = req_with(vec![msg]);

    // Act
    let v = translate_to_json(&cfg(), &req);

    // Assert: the single unknown-source image was dropped so the user
    // message has no content and was skipped entirely.
    assert_eq!(v["input"], json!([]));
}

// ---------------------------------------------------------------------------
// user file content (OpenAI-shape File -> Responses input_file)
// ---------------------------------------------------------------------------

#[test]
fn user_file_data_translates_to_input_file_with_filename() {
    // Arrange: OpenAI-shape file part carrying inline base64 + filename.
    let req = req_with(vec![user_file(json!({
        "filename": "draft.pdf",
        "file_data": "data:application/pdf;base64,JVBER"
    }))]);

    // Act
    let v = translate_to_json(&cfg(), &req);

    // Assert: an input_file item carries file_data + filename (no drop).
    let content = &v["input"][0]["content"][0];
    assert_eq!(content["type"], "input_file");
    assert_eq!(content["file_data"], "data:application/pdf;base64,JVBER");
    assert_eq!(content["filename"], "draft.pdf");
    assert!(content.get("file_id").is_none());
}

#[test]
fn user_file_id_only_translates_to_input_file_with_file_id() {
    // Arrange: OpenAI-shape file part referencing a prior upload.
    let req = req_with(vec![user_file(json!({"file_id": "file-abc123"}))]);

    // Act
    let v = translate_to_json(&cfg(), &req);

    // Assert: input_file item carries file_id; file_data/filename absent.
    let content = &v["input"][0]["content"][0];
    assert_eq!(content["type"], "input_file");
    assert_eq!(content["file_id"], "file-abc123");
    assert!(content.get("file_data").is_none());
    assert!(content.get("filename").is_none());
}

#[test]
fn user_file_with_no_carrier_forwards_as_a_bare_input_file() {
    // Arrange: a file part naming none of file_data, file_id, file_url.
    let req = req_with(vec![user_file(json!({"filename": "empty.pdf"}))]);

    // Act
    let v = translate_to_json(&cfg(), &req);

    // Assert
    assert_eq!(
        v["input"][0]["content"],
        json!([{"type": "input_file", "filename": "empty.pdf"}])
    );
}

#[test]
fn user_file_whose_only_carrier_is_not_a_string_is_refused_as_unrepresentable() {
    // Arrange
    let req = req_with(vec![user_file(json!({"file_id": 7, "filename": "a.pdf"}))]);

    // Act
    let err = translate(&cfg(), &req).expect_err("a non-string carrier has no slot");

    // Assert
    assert_eq!(err.refusal_reason(), Some(RefusalReason::Unrepresentable));
    assert!(
        err.to_string().contains("no string carrier"),
        "error was: {err}"
    );
}

#[test]
fn user_file_url_only_forwards_on_the_api_key_and_chatgpt_oauth_lanes() {
    // Arrange: a url with a non-ASCII path segment, so the carrier is copied
    // rather than re-encoded.
    let url = "https://example.test/r\u{e9}sum\u{e9}.pdf";
    let req = req_with(vec![user_file(json!({"file_url": url}))]);

    for lane in [cfg(), cfg_api_key()] {
        // Act
        let v = translate_to_json(&lane, &req);

        // Assert
        assert_eq!(
            v["input"][0]["content"],
            json!([{"type": "input_file", "file_url": url}])
        );
    }
}

#[test]
fn user_file_url_only_is_refused_on_the_mantle_lane() {
    // Arrange: the url is the part's only carrier.
    let url = "https://example.test/a.pdf";
    let req = req_with(vec![user_file(json!({"file_url": url}))]);

    // Act
    let err = translate(&cfg_bedrock_mantle(), &req).expect_err("mantle refuses a url-only file");

    // Assert: the refusal is counted under its reason and never echoes the url.
    assert_eq!(err.refusal_reason(), Some(RefusalReason::Unrepresentable));
    let msg = err.to_string();
    assert!(msg.contains("only file_url"), "message was: {msg}");
    assert!(!msg.contains("example.test"), "echoes the url: {msg}");
}

#[test]
fn user_file_on_the_mantle_lane_keeps_its_bytes_and_leaves_the_url_off() {
    // Arrange
    let req = req_with(vec![user_file(json!({
        "file_data": "data:application/pdf;base64,JVBER",
        "file_url": "https://example.test/a.pdf"
    }))]);

    // Act
    let v = translate_to_json(&cfg_bedrock_mantle(), &req);

    // Assert
    assert_eq!(
        v["input"][0]["content"],
        json!([{"type": "input_file", "file_data": "data:application/pdf;base64,JVBER"}])
    );
}

// ---------------------------------------------------------------------------
// image parts naming no bytes forward verbatim; only a value no slot holds
// is refused
// ---------------------------------------------------------------------------

#[test]
fn user_image_url_part_with_empty_or_absent_url_forwards_an_empty_image_url() {
    for (name, image_url) in [
        ("empty", json!({"url": "", "detail": "high"})),
        ("absent", json!({"detail": "high"})),
    ] {
        // Arrange
        let req = req_with(vec![user_parts(vec![
            text_part("look at this"),
            image_url_part(image_url),
        ])]);

        // Act
        let v = translate_to_json(&cfg(), &req);

        // Assert: the whole turn ships, the image beside its text.
        assert_eq!(
            v["input"][0]["content"],
            json!([
                {"type": "input_text", "text": "look at this"},
                {"type": "input_image", "image_url": "", "detail": "high"}
            ]),
            "{name}"
        );
    }
}

#[test]
fn tool_result_image_url_part_with_empty_or_absent_url_forwards_an_empty_image_url() {
    for (name, image_url) in [
        ("empty", json!({"url": ""})),
        ("absent", json!({"detail": "low"})),
    ] {
        // Arrange
        let req = req_with(vec![
            user_text("shot"),
            tool_message_parts("call_1", vec![image_url_part(image_url.clone())]),
        ]);

        // Act
        let v = translate_to_json(&cfg(), &req);

        // Assert
        let mut expected = json!({"type": "input_image", "image_url": ""});
        if let Some(detail) = image_url.get("detail") {
            expected["detail"] = detail.clone();
        }
        assert_eq!(v["input"][1]["output"], json!([expected]), "{name}");
    }
}

#[test]
fn user_image_source_with_empty_base64_data_forwards_an_empty_data_uri() {
    // Arrange
    let req = req_with(vec![user_parts(vec![image_part(json!({
        "type": "base64",
        "media_type": "image/png",
        "data": ""
    }))])]);

    // Act
    let v = translate_to_json(&cfg(), &req);

    // Assert
    assert_eq!(
        v["input"][0]["content"],
        json!([{"type": "input_image", "image_url": "data:image/png;base64,"}])
    );
}

#[test]
fn user_image_source_with_empty_url_forwards_an_empty_image_url() {
    // Arrange
    let req = req_with(vec![user_parts(vec![image_part(
        json!({"type": "url", "url": ""}),
    )])]);

    // Act
    let v = translate_to_json(&cfg(), &req);

    // Assert
    assert_eq!(
        v["input"][0]["content"],
        json!([{"type": "input_image", "image_url": ""}])
    );
}

#[test]
fn tool_result_image_source_with_empty_base64_data_forwards_an_empty_data_uri() {
    // Arrange
    let req = req_with(vec![
        user_text("shot"),
        tool_message_parts(
            "call_1",
            vec![image_part(json!({
                "type": "base64",
                "media_type": "image/png",
                "data": ""
            }))],
        ),
    ]);

    // Act
    let v = translate_to_json(&cfg(), &req);

    // Assert
    assert_eq!(
        v["input"][1]["output"],
        json!([{"type": "input_image", "image_url": "data:image/png;base64,"}])
    );
}

#[test]
fn user_image_source_with_absent_or_null_base64_data_forwards_an_empty_data_uri() {
    for (name, source) in [
        (
            "absent",
            json!({"type": "base64", "media_type": "image/png"}),
        ),
        (
            "null",
            json!({"type": "base64", "media_type": "image/png", "data": null}),
        ),
    ] {
        // Arrange
        let req = req_with(vec![user_parts(vec![image_part(source)])]);

        // Act
        let v = translate_to_json(&cfg(), &req);

        // Assert
        assert_eq!(
            v["input"][0]["content"],
            json!([{"type": "input_image", "image_url": "data:image/png;base64,"}]),
            "{name}"
        );
    }
}

#[test]
fn tool_result_image_source_with_absent_or_null_base64_data_forwards_an_empty_data_uri() {
    for (name, source) in [
        (
            "absent",
            json!({"type": "base64", "media_type": "image/png"}),
        ),
        (
            "null",
            json!({"type": "base64", "media_type": "image/png", "data": null}),
        ),
    ] {
        // Arrange
        let req = req_with(vec![
            user_text("shot"),
            tool_message_parts("call_1", vec![image_part(source)]),
        ]);

        // Act
        let v = translate_to_json(&cfg(), &req);

        // Assert
        assert_eq!(
            v["input"][1]["output"],
            json!([{"type": "input_image", "image_url": "data:image/png;base64,"}]),
            "{name}"
        );
    }
}

/// Asserts the exact error a non-string base64 `data` produces: variant,
/// provider, message, refusal reason and rendered text.
fn assert_non_string_data_refusal(messages: Vec<Message>, expected_msg: &str) {
    // Act
    let err = translate(&cfg(), &req_with(messages)).expect_err("non-string data must refuse");

    // Assert
    let text = err.to_string();
    match err {
        routectl_core::Error::NormalizeRequest(provider, msg, reason) => {
            assert_eq!(provider, "openai-responses:test");
            assert_eq!(msg, expected_msg);
            assert_eq!(reason, RefusalReason::Unrepresentable);
        }
        other => panic!("expected NormalizeRequest, got {other:?}"),
    }
    assert_eq!(
        text,
        format!("provider `openai-responses:test`: request normalization failed: {expected_msg}")
    );
}

#[test]
fn user_image_source_with_non_string_base64_data_refuses_with_the_exact_error() {
    // Arrange
    let messages = vec![user_parts(vec![image_part(
        json!({"type": "base64", "media_type": "image/png", "data": 7}),
    )])];

    // Act + Assert
    assert_non_string_data_refusal(
        messages,
        "image content part on a user message has a non-string `data`",
    );
}

#[test]
fn tool_result_image_source_with_non_string_base64_data_refuses_with_the_exact_error() {
    // Arrange
    let messages = vec![
        user_text("shot"),
        tool_message_parts(
            "call_1",
            vec![image_part(
                json!({"type": "base64", "media_type": "image/png", "data": [1]}),
            )],
        ),
    ];

    // Act + Assert
    assert_non_string_data_refusal(
        messages,
        "image content part in a tool result has a non-string `data`",
    );
}

#[test]
fn tool_result_image_source_with_empty_url_forwards_an_empty_image_url() {
    // Arrange
    let req = req_with(vec![
        user_text("shot"),
        tool_message_parts(
            "call_1",
            vec![image_part(json!({"type": "url", "url": ""}))],
        ),
    ]);

    // Act
    let v = translate_to_json(&cfg(), &req);

    // Assert
    assert_eq!(
        v["input"][1]["output"],
        json!([{"type": "input_image", "image_url": ""}])
    );
}

#[test]
fn image_values_no_string_slot_can_hold_are_refused_as_unrepresentable() {
    let rows = [
        (
            "user image_url not an object",
            vec![user_parts(vec![image_url_part(json!(
                "https://x.test/a.png"
            ))])],
            "is not an object",
        ),
        (
            "user image_url url not a string",
            vec![user_parts(vec![image_url_part(json!({"url": 7}))])],
            "non-string `url`",
        ),
        (
            "user base64 data not a string",
            vec![user_parts(vec![image_part(
                json!({"type": "base64", "media_type": "image/png", "data": 7}),
            )])],
            "non-string `data`",
        ),
        (
            "user url not a string",
            vec![user_parts(vec![image_part(
                json!({"type": "url", "url": []}),
            )])],
            "non-string `url`",
        ),
        (
            "tool image_url not an object",
            vec![
                user_text("shot"),
                tool_message_parts("call_1", vec![image_url_part(json!(null))]),
            ],
            "in a tool result is not an object",
        ),
        (
            "tool base64 data not a string",
            vec![
                user_text("shot"),
                tool_message_parts(
                    "call_1",
                    vec![image_part(json!({"type": "base64", "data": {}}))],
                ),
            ],
            "in a tool result has a non-string `data`",
        ),
        (
            "tool url not a string",
            vec![
                user_text("shot"),
                tool_message_parts(
                    "call_1",
                    vec![image_part(json!({"type": "url", "url": true}))],
                ),
            ],
            "in a tool result has a non-string `url`",
        ),
    ];
    for (name, messages, phrase) in rows {
        // Arrange
        let req = req_with(messages);

        // Act
        let err = translate(&cfg(), &req).expect_err(name);

        // Assert
        assert_eq!(
            err.refusal_reason(),
            Some(RefusalReason::Unrepresentable),
            "{name}"
        );
        let text = err.to_string();
        assert!(text.contains(phrase), "{name}: error was: {text}");
        assert!(!text.contains("x.test"), "{name}: echoes the value: {text}");
    }
}

// ---------------------------------------------------------------------------
// unmodeled content parts: forwarded from the Responses dialect, counted and
// declared from any other
// ---------------------------------------------------------------------------

/// The client block an unmodeled part was preserved from, with nested
/// members so a forward that rebuilt or flattened it would show.
fn unknown_block() -> Value {
    json!({
        "type": "input_audio_x",
        "audio": {"data": "AAAA", "format": "wav"},
        "segments": [1, {"label": "intro"}]
    })
}

fn unknown_part() -> ContentPart {
    let mut extras = unknown_block().as_object().cloned().expect("object");
    extras.remove("type");
    ContentPart::Other {
        type_tag: "input_audio_x".into(),
        cache_control: None,
        extras,
    }
}

/// What one translation of `messages` under `provenance` produced: the wire
/// body, the drop and lane-volume deltas, and the declared request edits.
struct UnknownPartRun {
    wire: Value,
    drop_delta: u64,
    seen_delta: u64,
    edits: Vec<(
        routectl_core::wire_check::EditSite,
        String,
        routectl_core::wire_check::EditKind,
    )>,
}

fn run_unknown_part(
    provenance: routectl_core::RequestProvenance,
    messages: Vec<Message>,
) -> UnknownPartRun {
    let tap = routectl_core::wire_check::WireTap::default();
    let mut req = req_with(messages);
    req.routectl_internal.provenance = provenance;
    req.routectl_internal.wire_tap = Some(tap.clone());

    let drops_before = responses_drop_count("content_part_unrepresentable");
    let seen_before = responses_lane_seen_count();
    let wire = translate_to_json(&cfg_api_key(), &req);
    let drop_delta = responses_drop_count("content_part_unrepresentable") - drops_before;
    let seen_delta = responses_lane_seen_count() - seen_before;

    let edits = tap
        .take_request()
        .edits(routectl_core::wire_check::Leg::Request)
        .iter()
        .map(|e| (e.site(), e.path().to_string(), e.kind()))
        .collect();
    UnknownPartRun {
        wire,
        drop_delta,
        seen_delta,
        edits,
    }
}

fn declares_unknown_part_remove(run: &UnknownPartRun) -> bool {
    run.edits.iter().any(|(site, path, kind)| {
        *site == routectl_core::wire_check::EditSite::DialectFieldStrip
            && path == "/messages/*/content/*"
            && *kind == routectl_core::wire_check::EditKind::Remove
    })
}

/// Rows by provenance: only the Responses dialect forwards; every other
/// source drops the part, counts it once and declares the Remove.
fn unknown_part_rows() -> [(&'static str, routectl_core::RequestProvenance, bool); 4] {
    use routectl_core::RequestProvenance as P;
    [
        ("responses ingress", P::ResponsesIngress, true),
        ("anthropic ingress", P::AnthropicIngress, false),
        ("chat ingress", P::OpenaiIngress, false),
        ("library", P::Library, false),
    ]
}

fn assert_unknown_part_policy(
    row: &str,
    forwards: bool,
    run: &UnknownPartRun,
    content: &Value,
    text_item: &Value,
) {
    // Positive control: the lane saw exactly this request, so a zero drop
    // delta is a real zero rather than a request that never translated.
    assert_eq!(run.seen_delta, 1, "{row}: lane_seen");
    let items = content.as_array().expect("content array");
    assert_eq!(items[0], *text_item, "{row}: neighbouring text ships");
    if forwards {
        assert_eq!(items.len(), 2, "{row}: {content}");
        assert_eq!(
            serde_json::to_vec(&items[1]).expect("serialize"),
            serde_json::to_vec(&unknown_block()).expect("serialize"),
            "{row}: the part reaches the wire byte-identical"
        );
        assert_eq!(run.drop_delta, 0, "{row}: a forward is not a drop");
        assert!(!declares_unknown_part_remove(run), "{row}: {:?}", run.edits);
    } else {
        assert_eq!(items.len(), 1, "{row}: the part is gone: {content}");
        assert_eq!(run.drop_delta, 1, "{row}: one drop per request");
        assert!(declares_unknown_part_remove(run), "{row}: {:?}", run.edits);
    }
}

#[test]
fn unknown_user_part_forwards_same_dialect_and_counts_otherwise() {
    for (row, provenance, forwards) in unknown_part_rows() {
        // Arrange: two unmodeled parts in one request still count once.
        let messages = vec![
            user_parts(vec![text_part("hello"), unknown_part()]),
            user_parts(vec![text_part("again"), unknown_part()]),
        ];

        // Act
        let run = run_unknown_part(provenance, messages);

        // Assert
        assert_unknown_part_policy(
            row,
            forwards,
            &run,
            &run.wire["input"][0]["content"],
            &json!({"type": "input_text", "text": "hello"}),
        );
    }
}

#[test]
fn unknown_assistant_part_forwards_same_dialect_and_counts_otherwise() {
    for (row, provenance, forwards) in unknown_part_rows() {
        // Arrange
        let messages = vec![
            user_text("hi"),
            assistant_parts(vec![text_part("answer"), unknown_part()]),
        ];

        // Act
        let run = run_unknown_part(provenance, messages);

        // Assert
        assert_unknown_part_policy(
            row,
            forwards,
            &run,
            &run.wire["input"][1]["content"],
            &json!({"type": "output_text", "text": "answer"}),
        );
    }
}

/// On Bedrock Mantle a Responses client's past refusal is sent as text and
/// is no drop; an unmodeled part beside it still is.
#[test]
fn mantle_sends_a_past_refusal_as_text_and_counts_only_its_unmodeled_neighbour() {
    let refusal: ContentPart =
        serde_json::from_value(json!({"type": "refusal", "refusal": "no"})).expect("part");
    for (row, neighbour, drops) in [
        ("refusal", None, 0),
        ("beside an unmodeled part", Some(unknown_part()), 1),
    ] {
        // Arrange
        let parts = std::iter::once(refusal.clone()).chain(neighbour).collect();
        let mut req = req_with(vec![user_text("hi"), assistant_parts(parts)]);
        req.routectl_internal.provenance = routectl_core::RequestProvenance::ResponsesIngress;

        // Act
        let before = responses_drop_count("content_part_unrepresentable");
        let wire = translate_to_json(&cfg_bedrock_mantle(), &req);
        let after = responses_drop_count("content_part_unrepresentable");

        // Assert
        assert_eq!(
            wire["input"][1]["content"],
            json!([{"type": "output_text", "text": "no"}]),
            "{row}"
        );
        assert_eq!(after - before, drops, "{row}");
    }
}

// ---------------------------------------------------------------------------
// unrepresentable tool-result parts still warn-drop, and their neighbours
// still ship
// ---------------------------------------------------------------------------

#[test]
fn tool_result_unrepresentable_part_drops_and_image_still_ships() {
    // Arrange: a Thinking part (no tool-output slot) beside a valid image
    // inside a tool result.
    let parts = vec![
        ContentPart::Known(KnownContentPart::Thinking {
            thinking: "marker-thinking".into(),
            signature: None,
            extras: serde_json::Map::new(),
        }),
        image_part(json!({"type": "url", "url": "https://example.com/shot.png"})),
    ];
    let req = req_with(vec![user_text("shot"), tool_message_parts("call_3", parts)]);

    // Act
    let before = responses_drop_count("tool_result_part_unsupported");
    let v = translate_to_json(&cfg(), &req);
    let after = responses_drop_count("tool_result_part_unsupported");

    // Assert: only the image survives; the request was not rejected, and the
    // Thinking part is counted under the tool-result drop class.
    assert_eq!(
        v["input"][1]["output"],
        json!([{"type": "input_image", "image_url": "https://example.com/shot.png"}])
    );
    assert_eq!(after - before, 1);
}

// Same incidental-trigger guard as `user_image_unknown_source_kind_warns_and_drops`.
#[test]
fn tool_result_unknown_image_source_kind_drops_and_text_still_ships() {
    // Arrange: an unknown source kind is forward-compat, not malformed.
    let parts = vec![
        text_part("here"),
        image_part(json!({"type": "s3", "bucket": "b", "key": "k.png"})),
    ];
    let req = req_with(vec![user_text("shot"), tool_message_parts("call_4", parts)]);

    // Act
    let v = translate_to_json(&cfg(), &req);

    // Assert
    assert_eq!(
        v["input"][1]["output"],
        json!([{"type": "input_text", "text": "here"}])
    );
}

// ---------------------------------------------------------------------------
// tool result with image parts
// ---------------------------------------------------------------------------

#[test]
fn tool_role_text_only_translates_to_string_output() {
    // Arrange: single text part -- common path.
    let req = req_with(vec![user_text("run"), tool_message("call_1", "result")]);

    // Act
    let v = translate_to_json(&cfg(), &req);

    // Assert: output is a flat string.
    let fco = &v["input"][1];
    assert_eq!(fco["type"], "function_call_output");
    assert_eq!(fco["call_id"], "call_1");
    assert_eq!(fco["output"], json!("result"));
}

#[test]
fn tool_role_with_image_part_translates_to_items_array() {
    // Arrange: tool result contains only an image (e.g. screenshot tool).
    let parts = vec![ContentPart::Known(KnownContentPart::Image {
        source: json!({
            "type": "base64",
            "media_type": "image/png",
            "data": "iVBORw"
        }),
        cache_control: None,
        extras: serde_json::Map::new(),
    })];
    let req = req_with(vec![
        user_text("screenshot"),
        tool_message_parts("call_9", parts),
    ]);

    // Act
    let v = translate_to_json(&cfg(), &req);

    // Assert: output is an items array with one input_image entry.
    let fco = &v["input"][1];
    assert_eq!(fco["type"], "function_call_output");
    assert_eq!(
        fco["output"],
        json!([
            {"type": "input_image", "image_url": "data:image/png;base64,iVBORw"}
        ])
    );
}

#[test]
fn tool_role_mixed_text_and_image_emits_items_array() {
    // Arrange: tool result has both text and an image.
    let parts = vec![
        ContentPart::Known(KnownContentPart::Text {
            text: "here is the screenshot".into(),
            citations: None,
            cache_control: None,
            extras: serde_json::Map::new(),
        }),
        ContentPart::Known(KnownContentPart::Image {
            source: json!({
                "type": "url",
                "url": "https://example.com/shot.png"
            }),
            cache_control: None,
            extras: serde_json::Map::new(),
        }),
    ];
    let req = req_with(vec![
        user_text("screenshot"),
        tool_message_parts("call_7", parts),
    ]);

    // Act
    let v = translate_to_json(&cfg(), &req);

    // Assert: mixed -> items array with both kinds present.
    let fco = &v["input"][1];
    assert_eq!(
        fco["output"],
        json!([
            {"type": "input_text", "text": "here is the screenshot"},
            {"type": "input_image", "image_url": "https://example.com/shot.png"}
        ])
    );
}

// ---------------------------------------------------------------------------
// client_metadata passthrough
// ---------------------------------------------------------------------------

#[test]
fn provider_extras_client_metadata_forwards() {
    // Arrange
    let mut req = req_with(vec![user_text("ping")]);
    req.provider_extras = Some(json!({
        "client_metadata": {"user_id": "u-123", "session": "s-abc"}
    }));

    // Act
    let v = translate_to_json(&cfg(), &req);

    // Assert: client_metadata forwarded verbatim.
    assert_eq!(
        v["client_metadata"],
        json!({"user_id": "u-123", "session": "s-abc"})
    );
}

// ---------------------------------------------------------------------------
// client_metadata: installation id (ChatgptOauth lane only)
// ---------------------------------------------------------------------------

/// A ChatgptOauth config carrying a resolved installation id.
fn cfg_with_installation_id(installation_id: &str) -> OpenAiResponsesConfig {
    let mut c = cfg();
    c.installation_id = Some(installation_id.into());
    c.client_identity = true;
    c
}

#[test]
fn installation_id_stamped_into_client_metadata_on_chatgpt_oauth() {
    // Arrange
    let req = req_with(vec![user_text("ping")]);

    // Act
    let v = translate_to_json(&cfg_with_installation_id("iid-abc"), &req);

    // Assert
    assert_eq!(
        v["client_metadata"],
        json!({"x-codex-installation-id": "iid-abc"}),
        "got: {v}"
    );
}

#[test]
fn installation_id_merges_alongside_request_client_metadata_keys() {
    // Arrange
    let mut req = req_with(vec![user_text("ping")]);
    req.provider_extras = Some(json!({
        "client_metadata": {"user_id": "u-123"}
    }));

    // Act
    let v = translate_to_json(&cfg_with_installation_id("iid-abc"), &req);

    // Assert
    assert_eq!(
        v["client_metadata"],
        json!({"user_id": "u-123", "x-codex-installation-id": "iid-abc"}),
        "got: {v}"
    );
}

#[test]
fn resolved_installation_id_wins_over_request_supplied_value() {
    // Arrange: a request-reachable client_metadata already carrying the key.
    let mut req = req_with(vec![user_text("ping")]);
    req.provider_extras = Some(json!({
        "client_metadata": {"x-codex-installation-id": "spoofed-iid"}
    }));

    // Act
    let v = translate_to_json(&cfg_with_installation_id("iid-abc"), &req);

    // Assert
    assert_eq!(
        v["client_metadata"]["x-codex-installation-id"], "iid-abc",
        "resolved installation id must win over a request-supplied one: {v}"
    );
}

#[test]
fn non_object_client_metadata_is_replaced_with_installation_id_object() {
    // Arrange: a request-supplied non-object client_metadata, which would
    // otherwise suppress the stamp entirely.
    let mut req = req_with(vec![user_text("ping")]);
    req.provider_extras = Some(json!({
        "client_metadata": "not-an-object"
    }));

    // Act
    let v = translate_to_json(&cfg_with_installation_id("iid-abc"), &req);

    // Assert
    assert_eq!(
        v["client_metadata"],
        json!({"x-codex-installation-id": "iid-abc"}),
        "non-object client_metadata must be replaced by the stamped object: {v}"
    );
}

#[test]
fn absent_installation_id_creates_no_client_metadata_object() {
    // Arrange: the default ChatgptOauth cfg resolves no installation id.
    let req = req_with(vec![user_text("ping")]);
    assert!(
        cfg().installation_id.is_none(),
        "fixture guard: cfg() must carry no installation_id"
    );

    // Act
    let v = translate_to_json(&cfg(), &req);

    // Assert
    assert!(
        v.get("client_metadata").is_none(),
        "no installation_id must leave client_metadata absent: {v}"
    );
}

#[test]
fn api_key_lane_body_omits_installation_id_from_client_metadata() {
    // Arrange: an ApiKey config carrying an installation_id, which would
    // be stamped on the ChatgptOauth lane.
    let mut c = cfg_api_key();
    c.installation_id = Some("iid-abc".into());
    assert_eq!(
        c.auth_kind,
        AuthKind::ApiKey,
        "fixture guard: this negative must run on the ApiKey lane"
    );
    let req = req_with(vec![user_text("ping")]);

    // Act
    let v = translate_to_json(&c, &req);

    // Assert
    assert!(
        v.get("client_metadata").is_none(),
        "ApiKey lane must carry no codex installation id: {v}"
    );
}
