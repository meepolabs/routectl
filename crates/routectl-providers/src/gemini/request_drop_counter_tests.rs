// Three-assertion pinning set for every counted drop this egress performs:
// the diagnostic fired at its declared level via real `tracing` capture, the
// dropped content is ABSENT FROM THE EMITTED WIRE VALUE (the serialized
// request body, not the typed struct -- a field can survive serialization
// inside an opaque payload while the typed view looks clean), and a
// similar-but-representable sibling SURVIVES in that same emitted value.
//
// `include!`d into the `tests` module of `request.rs`; imports live there.

/// The `(gemini, <class>)` counter's current value, read back through the
/// public snapshot. `0` before the key's first increment.
fn gemini_drop_count(class: &str) -> u64 {
    crate::translation_drop_metrics::translation_drop_snapshot()
        .into_iter()
        .find(|e| e.lane == "gemini" && e.drop_class == class)
        .map_or(0, |e| e.drop_count)
}

/// The lane's request-volume denominator, read through the registry's own
/// accessor rather than off an arbitrary drop row.
fn gemini_lane_seen_count() -> u64 {
    crate::translation_drop_metrics::translation_lane_seen("gemini")
}

/// The serialized wire body, which is what actually ships upstream. Assert
/// against THIS rather than the typed `GenerateContentRequest`: a dropped
/// field that rode along inside an opaque payload is invisible in the typed
/// view and visible here.
fn wire_body(req: &ChatRequest) -> Value {
    let translated = translate("gemini:test", req).expect("translate ok");
    serde_json::to_value(&translated).expect("serialize ok")
}

/// A single-part user turn's request, the shape `parts_for` builds.
fn req_with_single_part(part: ContentPart) -> ChatRequest {
    ChatRequest {
        model: "gemini-2.5-pro".into(),
        messages: vec![user_with_parts(vec![part])].into(),
        ..Default::default()
    }
}

/// A user turn holding the drop-triggering part AND a representable text
/// sibling, so one emitted body carries both the absence and the survival.
fn req_with_part_beside_text(part: ContentPart, text: &str) -> ChatRequest {
    ChatRequest {
        model: "gemini-2.5-pro".into(),
        messages: vec![user_with_parts(vec![
            part,
            ContentPart::Known(KnownContentPart::Text {
                text: text.into(),
                citations: None,
                cache_control: None,
                extras: serde_json::Map::new(),
            }),
        ])]
        .into(),
        ..Default::default()
    }
}

/// Every `text` string anywhere in the emitted body, so a "did the payload
/// leak as prose" assertion cannot be fooled by nesting depth.
fn rendered(body: &Value) -> String {
    serde_json::to_string(body).expect("render")
}

// ---------------------------------------------------------------------------
// The lane denominator sits on the every-request path
// ---------------------------------------------------------------------------

/// The denominator must count a CLEAN request too -- a lane-seen count that
/// only moves on drops makes `drop_rate()` report 1.0 forever.
///
/// The delta is exactly one, so a second site on the lane fails here too. The
/// "at most one call site per lane" half of the property is a grep-level fact,
/// welded by the census rather than reachable from inside one test.
#[test]
fn a_clean_request_moves_the_lane_denominator() {
    // Arrange -- the snapshot exposes a lane's denominator only through one of
    // that lane's drop entries, so a request that DOES drop runs first to
    // establish a key; the clean request under test follows.
    let dropping = req_with_single_part(ContentPart::Known(KnownContentPart::Image {
        source: json!({"type": "url", "url": "https://example.com/cat.png"}),
        cache_control: None,
        extras: serde_json::Map::new(),
    }));
    let _ = translate("gemini:test", &dropping).expect("translate ok");
    let clean = base_req();

    // Act
    let before = gemini_lane_seen_count();
    let _ = translate("gemini:test", &clean).expect("translate ok");
    let after = gemini_lane_seen_count();

    // Assert
    assert_eq!(
        after - before,
        1,
        "a clean request must tick the lane denominator exactly once"
    );
}

/// A request with several dropped blocks of ONE class is one drop EVENT.
#[test]
fn three_dropped_blocks_of_one_class_count_as_one_drop() {
    // Arrange -- three url-shape image sources in one turn.
    let url_image = || {
        ContentPart::Known(KnownContentPart::Image {
            source: json!({"type": "url", "url": "https://example.com/cat.png"}),
            cache_control: None,
            extras: serde_json::Map::new(),
        })
    };
    let req = ChatRequest {
        model: "gemini-2.5-pro".into(),
        messages: vec![user_with_parts(vec![url_image(), url_image(), url_image()])].into(),
        ..Default::default()
    };

    // Act
    let before = gemini_drop_count("image_source_no_inline_bytes");
    let _ = translate("gemini:test", &req).expect("translate ok");
    let after = gemini_drop_count("image_source_no_inline_bytes");

    // Assert
    assert_eq!(
        after - before,
        1,
        "three dropped blocks of one class are one drop EVENT, not three"
    );
}

// ---------------------------------------------------------------------------
// image_source_no_inline_bytes
// ---------------------------------------------------------------------------

#[test]
fn image_source_drop_bumps_the_counter_once_per_request() {
    // Arrange -- a url-shape Anthropic image source carries no bytes, beside a
    // representable text sibling.
    let part = ContentPart::Known(KnownContentPart::Image {
        source: json!({"type": "url", "url": "https://example.com/cat.png"}),
        cache_control: None,
        extras: serde_json::Map::new(),
    });
    let req = req_with_part_beside_text(part, "describe this");

    // Act
    let before = gemini_drop_count("image_source_no_inline_bytes");
    let mut body = Value::Null;
    let events = routectl_testkit::capture_events(|| body = wire_body(&req));
    let after = gemini_drop_count("image_source_no_inline_bytes");

    // Assert 1 -- the WARN fired.
    assert_warned(&events, "dropping non-base64 image source");
    // Assert 2 -- absent from the EMITTED WIRE VALUE, not merely from the
    // typed parts vector.
    let wire = rendered(&body);
    assert!(
        !wire.contains("inlineData") && !wire.contains("example.com/cat.png"),
        "no inlineData and no smuggled URL may reach the wire: {wire}"
    );
    // Assert 3 -- the representable sibling survived in that same body.
    assert!(
        wire.contains("describe this"),
        "the representable text sibling must survive: {wire}"
    );
    assert_eq!(after - before, 1, "one counted drop for the request");
}

/// POSITIVE CONTROL: a base64 image source -- the representable sibling shape
/// of the arm above -- reaches the wire as `inlineData` and counts nothing.
#[test]
fn base64_image_source_survives_and_counts_no_drop() {
    // Arrange
    let part = ContentPart::Known(KnownContentPart::Image {
        source: json!({"type": "base64", "media_type": "image/png", "data": "iVBORw0KGgo="}),
        cache_control: None,
        extras: serde_json::Map::new(),
    });
    let req = req_with_single_part(part);

    // Act
    let before = gemini_drop_count("image_source_no_inline_bytes");
    let mut body = Value::Null;
    let events = routectl_testkit::capture_events(|| body = wire_body(&req));
    let after = gemini_drop_count("image_source_no_inline_bytes");

    // Assert
    let wire = rendered(&body);
    assert!(
        wire.contains("iVBORw0KGgo=") && wire.contains("image/png"),
        "a representable image must reach the wire intact: {wire}"
    );
    assert!(
        !events.iter().any(|e| e.level == tracing::Level::WARN),
        "a representable image must not warn: {events:?}"
    );
    assert_eq!(after - before, 0, "nothing was dropped, nothing counted");
}

// ---------------------------------------------------------------------------
// image_url_data_uri_unparseable
// ---------------------------------------------------------------------------

#[test]
fn image_url_data_uri_drop_bumps_the_counter_once_per_request() {
    // Arrange -- a data: URI with no `;base64,` separator. Shipping it as text
    // would bill the caller for the payload as prose.
    let req = req_with_part_beside_text(
        image_url_part("data:image/png,notbase64payload"),
        "what is this",
    );

    // Act
    let before = gemini_drop_count("image_url_data_uri_unparseable");
    let mut body = Value::Null;
    let events = routectl_testkit::capture_events(|| body = wire_body(&req));
    let after = gemini_drop_count("image_url_data_uri_unparseable");

    // Assert
    assert_warned(&events, "dropping data: image_url");
    let wire = rendered(&body);
    assert!(
        !wire.contains("notbase64payload"),
        "the payload must not ride to the wire as prose: {wire}"
    );
    assert!(
        wire.contains("what is this"),
        "the representable text sibling must survive: {wire}"
    );
    assert_eq!(after - before, 1, "one counted drop for the request");
}

/// POSITIVE CONTROL: a parseable base64 data URI -- the representable sibling
/// of the arm above -- becomes `inlineData` and counts nothing.
#[test]
fn parseable_data_uri_image_url_survives_and_counts_no_drop() {
    // Arrange
    let req = req_with_single_part(image_url_part("data:image/png;base64,iVBORw0KGgo="));

    // Act
    let before = gemini_drop_count("image_url_data_uri_unparseable");
    let body = wire_body(&req);
    let after = gemini_drop_count("image_url_data_uri_unparseable");

    // Assert
    let wire = rendered(&body);
    assert!(
        wire.contains("iVBORw0KGgo=") && wire.contains("inlineData"),
        "a parseable data URI must land as inlineData: {wire}"
    );
    assert_eq!(after - before, 0);
}

/// Where an `image_url` lands on the wire.
#[derive(Debug, PartialEq, Eq)]
enum ImageUrlWire {
    /// Inline bytes carrying this base64 payload.
    Inline(&'static str),
    /// Dropped: neither a text part nor inline data carries it.
    Dropped,
    /// Passed through verbatim as a text part.
    Text,
}

/// The `text` and `inlineData.data` strings of every emitted part.
fn emitted_texts_and_inline(body: &Value) -> (Vec<String>, Vec<String>) {
    let parts = body["contents"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|c| c["parts"].as_array().into_iter().flatten());
    let (mut texts, mut inline) = (Vec::new(), Vec::new());
    for part in parts {
        if let Some(t) = part["text"].as_str() {
            texts.push(t.to_owned());
        }
        if let Some(d) = part["inlineData"]["data"].as_str() {
            inline.push(d.to_owned());
        }
    }
    (texts, inline)
}

/// The scheme check reads the first five bytes of client text, which need
/// not end on a char boundary; mixed-case `data:` must still never ship as
/// prose.
#[test]
fn image_url_scheme_check_is_char_boundary_safe_and_case_insensitive() {
    let rows: [(&str, &str, ImageUrlWire); 7] = [
        (
            "4-byte ascii prefix then 2-byte char over byte 5",
            "data\u{e9}:image/png;base64,iVBORw0KGgo=",
            ImageUrlWire::Text,
        ),
        (
            "3-byte char straddling byte 5",
            "abc\u{20ac}def",
            ImageUrlWire::Text,
        ),
        (
            "4-byte char straddling byte 5",
            "ht\u{1f600}tps://example.com/a.png",
            ImageUrlWire::Text,
        ),
        (
            "uppercase scheme, parseable",
            "DATA:image/png;base64,iVBORw0KGgo=",
            ImageUrlWire::Inline("iVBORw0KGgo="),
        ),
        (
            "mixed-case scheme, unparseable",
            "DaTa:image/png,notbase64payload",
            ImageUrlWire::Dropped,
        ),
        (
            "exactly the scheme and nothing else",
            "data:",
            ImageUrlWire::Dropped,
        ),
        (
            "plain https",
            "https://example.com/cat.png",
            ImageUrlWire::Text,
        ),
    ];
    for (name, url, expected) in rows {
        // Arrange
        let req = req_with_part_beside_text(image_url_part(url), "what is this");

        // Act
        let body = wire_body(&req);

        // Assert
        let (texts, inline) = emitted_texts_and_inline(&body);
        assert!(
            texts.iter().any(|t| t == "what is this"),
            "{name}: the text sibling must survive: {body}"
        );
        let url_as_text = texts.iter().any(|t| t == url);
        let observed = match (url_as_text, inline.as_slice()) {
            (true, []) => ImageUrlWire::Text,
            (false, []) => ImageUrlWire::Dropped,
            (false, [data]) if data == "iVBORw0KGgo=" => ImageUrlWire::Inline("iVBORw0KGgo="),
            _ => panic!("{name}: unexpected wire shape: {body}"),
        };
        assert_eq!(observed, expected, "{name}: {body}");
    }
}

// ---------------------------------------------------------------------------
// file_no_inline_bytes -- the arm that had a WARN and no test at all
// ---------------------------------------------------------------------------

/// The `file_id` reference form names an upload in the OpenAI Files namespace
/// that Gemini cannot resolve, and `Part` has no reference-by-id member.
#[test]
fn file_no_inline_bytes_drop_bumps_the_counter_once_per_request() {
    // Arrange
    let req = req_with_part_beside_text(file_part(json!({"file_id": "file-abc123"})), "summarize");

    // Act
    let before = gemini_drop_count("file_no_inline_bytes");
    let mut body = Value::Null;
    let events = routectl_testkit::capture_events(|| body = wire_body(&req));
    let after = gemini_drop_count("file_no_inline_bytes");

    // Assert
    assert_warned(
        &events,
        "dropping file part with no inline base64 file_data",
    );
    let wire = rendered(&body);
    assert!(
        !wire.contains("file-abc123") && !wire.contains("inlineData"),
        "the unresolvable file reference must not reach the wire: {wire}"
    );
    assert!(
        wire.contains("summarize"),
        "the representable text sibling must survive: {wire}"
    );
    assert_eq!(after - before, 1, "one counted drop for the request");
}

/// A non-data-URI `file_data` loses the same way and counts the same class.
#[test]
fn non_data_uri_file_data_drop_bumps_the_same_counter() {
    // Arrange
    let req = req_with_part_beside_text(
        file_part(json!({
            "filename": "report.pdf",
            "file_data": "https://example.com/report.pdf",
        })),
        "read it",
    );

    // Act
    let before = gemini_drop_count("file_no_inline_bytes");
    let mut body = Value::Null;
    let events = routectl_testkit::capture_events(|| body = wire_body(&req));
    let after = gemini_drop_count("file_no_inline_bytes");

    // Assert
    assert_warned(
        &events,
        "dropping file part with no inline base64 file_data",
    );
    let wire = rendered(&body);
    assert!(
        !wire.contains("example.com/report.pdf"),
        "the unfetchable URL must not ride to the wire: {wire}"
    );
    assert!(wire.contains("read it"));
    assert_eq!(after - before, 1);
}

/// POSITIVE CONTROL: the base64-upload form -- the representable sibling of
/// the two arms above -- reaches the wire as `inlineData` and counts nothing.
#[test]
fn base64_file_data_survives_and_counts_no_drop() {
    // Arrange
    let req = req_with_single_part(file_part(json!({
        "filename": "report.pdf",
        "file_data": "data:application/pdf;base64,JVBERi0xLjQK",
    })));

    // Act
    let before = gemini_drop_count("file_no_inline_bytes");
    let mut body = Value::Null;
    let events = routectl_testkit::capture_events(|| body = wire_body(&req));
    let after = gemini_drop_count("file_no_inline_bytes");

    // Assert
    let wire = rendered(&body);
    assert!(
        wire.contains("JVBERi0xLjQK") && wire.contains("application/pdf"),
        "the base64 upload form must reach the wire intact: {wire}"
    );
    assert!(
        !events.iter().any(|e| e.level == tracing::Level::WARN),
        "a representable file part must not warn: {events:?}"
    );
    assert_eq!(after - before, 0, "nothing was dropped, nothing counted");
}

// ---------------------------------------------------------------------------
// document_source_no_inline_bytes
// ---------------------------------------------------------------------------

#[test]
fn document_source_drop_bumps_the_counter_once_per_request() {
    // Arrange -- a url-shape Anthropic document source has no bytes.
    let req = req_with_part_beside_text(
        document_part(json!({"type": "url", "url": "https://example.com/report.pdf"})),
        "summarize it",
    );

    // Act
    let before = gemini_drop_count("document_source_no_inline_bytes");
    let mut body = Value::Null;
    let events = routectl_testkit::capture_events(|| body = wire_body(&req));
    let after = gemini_drop_count("document_source_no_inline_bytes");

    // Assert
    assert_warned(&events, "dropping non-base64 document source");
    let wire = rendered(&body);
    assert!(
        !wire.contains("example.com/report.pdf") && !wire.contains("inlineData"),
        "no zero-byte document and no smuggled URL may reach the wire: {wire}"
    );
    assert!(wire.contains("summarize it"));
    assert_eq!(after - before, 1, "one counted drop for the request");
}

/// An empty-payload base64 document loses the same way, same class.
#[test]
fn empty_base64_document_drop_bumps_the_same_counter() {
    // Arrange
    let req = req_with_part_beside_text(
        document_part(json!({
            "type": "base64", "media_type": "application/pdf", "data": "",
        })),
        "read it",
    );

    // Act
    let before = gemini_drop_count("document_source_no_inline_bytes");
    let mut body = Value::Null;
    let events = routectl_testkit::capture_events(|| body = wire_body(&req));
    let after = gemini_drop_count("document_source_no_inline_bytes");

    // Assert
    assert_warned(&events, "dropping base64 document source with empty data");
    let wire = rendered(&body);
    assert!(
        !wire.contains("inlineData"),
        "a zero-byte document must not become an inlineData part: {wire}"
    );
    assert!(wire.contains("read it"));
    assert_eq!(after - before, 1);
}

/// POSITIVE CONTROL: a base64 document source survives and counts nothing.
#[test]
fn base64_document_source_survives_and_counts_no_drop() {
    // Arrange
    let req = req_with_single_part(document_part(json!({
        "type": "base64", "media_type": "application/pdf", "data": "JVBERi0xLjQK",
    })));

    // Act
    let before = gemini_drop_count("document_source_no_inline_bytes");
    let body = wire_body(&req);
    let after = gemini_drop_count("document_source_no_inline_bytes");

    // Assert
    let wire = rendered(&body);
    assert!(
        wire.contains("JVBERi0xLjQK"),
        "a representable document must reach the wire: {wire}"
    );
    assert_eq!(after - before, 0);
}

// ---------------------------------------------------------------------------
// redacted_thinking_unsupported (arm fixed by an earlier task; the counter is
// what this closes -- the drop warned but was never counted)
// ---------------------------------------------------------------------------

#[test]
fn redacted_thinking_drop_bumps_the_counter_once_per_request() {
    // Arrange -- the opaque payload has no Gemini `Part` slot, beside an
    // ordinary thinking part that DOES.
    let req = ChatRequest {
        model: "gemini-2.5-pro".into(),
        messages: vec![user_with_parts(vec![
            redacted_thinking_part("AAECAwQFRedactedBlob"),
            thinking_part("visible reasoning"),
        ])]
        .into(),
        ..Default::default()
    };

    // Act
    let before = gemini_drop_count("redacted_thinking_unsupported");
    let mut body = Value::Null;
    let events = routectl_testkit::capture_events(|| body = wire_body(&req));
    let after = gemini_drop_count("redacted_thinking_unsupported");

    // Assert
    assert_debug_once(&events, "dropping redacted-thinking part");
    let wire = rendered(&body);
    assert!(
        !wire.contains("AAECAwQFRedactedBlob"),
        "the redacted payload must not reach the wire by any path: {wire}"
    );
    assert!(
        wire.contains("visible reasoning"),
        "the representable thinking sibling must survive: {wire}"
    );
    assert_eq!(after - before, 1, "one counted drop for the request");
}

/// POSITIVE CONTROL: an ordinary thinking part alone travels the sibling
/// `Thinking` arm, survives, and counts nothing.
#[test]
fn ordinary_thinking_part_survives_and_counts_no_drop() {
    // Arrange
    let req = req_with_single_part(thinking_part("reasoning about the answer"));

    // Act
    let before = gemini_drop_count("redacted_thinking_unsupported");
    let mut body = Value::Null;
    let events = routectl_testkit::capture_events(|| body = wire_body(&req));
    let after = gemini_drop_count("redacted_thinking_unsupported");

    // Assert
    let wire = rendered(&body);
    assert!(
        wire.contains("reasoning about the answer"),
        "an un-redacted thinking part must survive: {wire}"
    );
    assert!(
        !events
            .iter()
            .any(|e| e.level == tracing::Level::WARN || e.message.contains("redacted-thinking")),
        "an ordinary thinking part must not warn or report a redacted drop: {events:?}"
    );
    assert_eq!(after - before, 0);
}

// ---------------------------------------------------------------------------
// foreign_reasoning_unreplayable
// ---------------------------------------------------------------------------

/// A `reasoning_details` entry with a foreign `format` tag.
fn reasoning_detail(format: &str, text: &str) -> routectl_core::ReasoningDetail {
    routectl_core::ReasoningDetail {
        kind: routectl_core::ReasoningDetailKind::Text,
        id: None,
        format: Some(format.to_string()),
        index: Some(0),
        payload: json!({"text": text}),
    }
}

/// An assistant turn carrying `details` plus visible text.
fn assistant_with_reasoning(details: Vec<routectl_core::ReasoningDetail>) -> ChatRequest {
    ChatRequest {
        model: "gemini-2.5-pro".into(),
        messages: vec![
            make_user("q"),
            Message {
                role: Role::Assistant,
                content: MessageContent::Text("the answer".into()),
                refusal: None,
                reasoning: None,
                reasoning_details: details,
                name: None,
                tool_call_id: None,
                tool_calls: None,
                extras: serde_json::Map::new(),
            },
        ]
        .into(),
        ..Default::default()
    }
}

#[test]
fn foreign_reasoning_drop_bumps_the_counter_once_per_request() {
    // Arrange -- one foreign detail (unreplayable) beside one Gemini-origin
    // detail (replayable).
    let req = assistant_with_reasoning(vec![
        reasoning_detail("anthropic-v1", "foreign chain of thought"),
        routectl_core::ReasoningDetail {
            kind: routectl_core::ReasoningDetailKind::Text,
            id: None,
            format: Some(crate::gemini::GEMINI_FORMAT.to_string()),
            index: Some(1),
            payload: json!({"text": "native thought", "thought_signature": "sig9"}),
        },
    ]);

    // Act
    let before = gemini_drop_count("foreign_reasoning_unreplayable");
    let mut body = Value::Null;
    let events = routectl_testkit::capture_events(|| body = wire_body(&req));
    let after = gemini_drop_count("foreign_reasoning_unreplayable");

    // Assert 1 -- the DEBUG fired with its structured count.
    assert!(
        events.iter().any(|e| e.level == tracing::Level::DEBUG
            && e.message.contains("skipping reasoning details")
            && e.field("skipped_count") == Some("1")),
        "the skip must be observable with its count: {events:?}"
    );
    // Assert 2 -- absent from the emitted wire value.
    let wire = rendered(&body);
    assert!(
        !wire.contains("foreign chain of thought"),
        "foreign reasoning must not reach the wire: {wire}"
    );
    // Assert 3 -- the replayable sibling survived, signature intact.
    assert!(
        wire.contains("native thought") && wire.contains("sig9"),
        "Gemini-origin reasoning must replay with its signature: {wire}"
    );
    assert_eq!(after - before, 1, "one counted drop for the request");
}

/// POSITIVE CONTROL: an all-native reasoning array replays whole and counts
/// nothing, proving the assertion above is tied to the foreign tag.
#[test]
fn native_reasoning_only_replays_and_counts_no_drop() {
    // Arrange
    let req = assistant_with_reasoning(vec![routectl_core::ReasoningDetail {
        kind: routectl_core::ReasoningDetailKind::Text,
        id: None,
        format: Some(crate::gemini::GEMINI_FORMAT.to_string()),
        index: Some(0),
        payload: json!({"text": "native thought"}),
    }]);

    // Act
    let before = gemini_drop_count("foreign_reasoning_unreplayable");
    let mut body = Value::Null;
    let events = routectl_testkit::capture_events(|| body = wire_body(&req));
    let after = gemini_drop_count("foreign_reasoning_unreplayable");

    // Assert
    assert!(rendered(&body).contains("native thought"));
    assert!(
        !events
            .iter()
            .any(|e| e.message.contains("skipping reasoning details")),
        "an all-native array must not trip the skip path: {events:?}"
    );
    assert_eq!(after - before, 0);
}

// ---------------------------------------------------------------------------
// unknown_content_block_unrepresentable
// ---------------------------------------------------------------------------

#[test]
fn unknown_content_block_drop_bumps_the_counter_once_per_request() {
    // Arrange -- a block whose `type` tag the canonical schema does not model.
    let unknown: ContentPart = serde_json::from_value(json!({
        "type": "video_frame_ref",
        "frame_uri": "unmodeled://frame/7",
    }))
    .expect("an unmodeled block deserializes into ContentPart::Other");
    let req = req_with_part_beside_text(unknown, "describe the frame");

    // Act
    let before = gemini_drop_count("unknown_content_block_unrepresentable");
    let mut body = Value::Null;
    let events = routectl_testkit::capture_events(|| body = wire_body(&req));
    let after = gemini_drop_count("unknown_content_block_unrepresentable");

    // Assert
    assert!(
        events.iter().any(|e| e.level == tracing::Level::DEBUG
            && e.message.contains("skipping unknown content block type")
            && e.field("type_tag") == Some("video_frame_ref")),
        "the skip must name the dropped tag at DEBUG: {events:?}"
    );
    let wire = rendered(&body);
    assert!(
        !wire.contains("video_frame_ref") && !wire.contains("unmodeled://frame/7"),
        "an unmodeled block must not reach the wire in any form: {wire}"
    );
    assert!(
        wire.contains("describe the frame"),
        "the representable text sibling must survive: {wire}"
    );
    assert_eq!(after - before, 1, "one counted drop for the request");
}

/// A Responses client's past refusal is sent as text and is no drop; an
/// unmodeled block beside it still is.
#[test]
fn a_past_refusal_part_is_sent_as_text_and_only_its_unmodeled_neighbour_counts() {
    for (row, neighbour, drops) in [
        ("refusal", None, 0),
        (
            "beside an unmodeled block",
            Some(json!({"type": "video_frame_ref"})),
            1,
        ),
    ] {
        // Arrange
        let parts: Vec<Value> = std::iter::once(json!({"type": "refusal", "refusal": "no"}))
            .chain(neighbour)
            .collect();
        let mut req: ChatRequest = serde_json::from_value(json!({
            "model": "gemini-2.5-pro",
            "messages": [{"role": "assistant", "content": parts}],
        }))
        .expect("request");
        req.routectl_internal.provenance = routectl_core::RequestProvenance::ResponsesIngress;

        // Act
        let before = gemini_drop_count("unknown_content_block_unrepresentable");
        let body = provider_body("gemini:test", &req).expect("body");
        let after = gemini_drop_count("unknown_content_block_unrepresentable");

        // Assert
        assert_eq!(
            body["contents"][0]["parts"],
            json!([{"text": "no"}]),
            "{row}"
        );
        assert_eq!(after - before, drops, "{row}");
    }
}

/// POSITIVE CONTROL: a MODELED block type in the same position survives and
/// counts nothing, proving the assertion above exercises the unknown-tag arm.
#[test]
fn modeled_content_block_survives_and_counts_no_drop() {
    // Arrange
    let known: ContentPart = serde_json::from_value(json!({
        "type": "text",
        "text": "plain text block",
    }))
    .expect("a modeled block deserializes");
    let req = req_with_single_part(known);

    // Act
    let before = gemini_drop_count("unknown_content_block_unrepresentable");
    let mut body = Value::Null;
    let events = routectl_testkit::capture_events(|| body = wire_body(&req));
    let after = gemini_drop_count("unknown_content_block_unrepresentable");

    // Assert
    assert!(rendered(&body).contains("plain text block"));
    assert!(
        !events
            .iter()
            .any(|e| e.message.contains("skipping unknown content block")),
        "a modeled block must not trip the unknown-tag arm: {events:?}"
    );
    assert_eq!(after - before, 0);
}

// ---------------------------------------------------------------------------
// tool_call_no_function_object
// ---------------------------------------------------------------------------

/// An assistant turn carrying raw OpenAI-shape `tool_calls` values.
fn assistant_with_raw_tool_calls(tool_calls: Vec<Value>) -> ChatRequest {
    ChatRequest {
        model: "gemini-2.5-pro".into(),
        messages: vec![Message {
            role: Role::Assistant,
            content: MessageContent::Null,
            refusal: None,
            reasoning: None,
            reasoning_details: Vec::new(),
            name: None,
            tool_call_id: None,
            tool_calls: Some(tool_calls),
            extras: serde_json::Map::new(),
        }]
        .into(),
        ..Default::default()
    }
}

#[test]
fn tool_call_without_function_drop_bumps_the_counter_once_per_request() {
    // Arrange -- one entry with no `function` object (no name to correlate on)
    // beside a well-formed one.
    let req = assistant_with_raw_tool_calls(vec![
        json!({"id": "call_broken", "type": "function"}),
        json!({
            "id": "call_ok",
            "type": "function",
            "function": {"name": "get_weather", "arguments": "{\"city\":\"Paris\"}"}
        }),
    ]);

    // Act
    let before = gemini_drop_count("tool_call_no_function_object");
    let mut body = Value::Null;
    let events = routectl_testkit::capture_events(|| body = wire_body(&req));
    let after = gemini_drop_count("tool_call_no_function_object");

    // Assert
    assert!(
        events.iter().any(|e| e.level == tracing::Level::DEBUG
            && e.message.contains("tool_call missing 'function' field")),
        "the skip must be observable at DEBUG: {events:?}"
    );
    let wire = rendered(&body);
    assert!(
        !wire.contains("call_broken"),
        "the unnamed call must not reach the wire: {wire}"
    );
    assert!(
        wire.contains("get_weather") && wire.contains("Paris"),
        "the well-formed sibling call must survive: {wire}"
    );
    assert_eq!(after - before, 1, "one counted drop for the request");
}

/// POSITIVE CONTROL: an all-well-formed `tool_calls` array counts nothing.
#[test]
fn well_formed_tool_calls_survive_and_count_no_drop() {
    // Arrange
    let req = assistant_with_raw_tool_calls(vec![json!({
        "id": "call_ok",
        "type": "function",
        "function": {"name": "get_weather", "arguments": "{}"}
    })]);

    // Act
    let before = gemini_drop_count("tool_call_no_function_object");
    let body = wire_body(&req);
    let after = gemini_drop_count("tool_call_no_function_object");

    // Assert
    assert!(rendered(&body).contains("get_weather"));
    assert_eq!(after - before, 0);
}

// ---------------------------------------------------------------------------
// tool_def_unnamed
// ---------------------------------------------------------------------------

#[test]
fn unnamed_tool_def_drop_bumps_the_counter_once_per_request() {
    // Arrange -- a hosted-tool shape with no function name, beside a named
    // function tool that IS representable.
    use routectl_core::ToolDef;
    let req = ChatRequest {
        model: "gemini-2.5-pro".into(),
        messages: vec![make_user("go")].into(),
        tools: Some(vec![
            ToolDef::Other(json!({"type": "file_search"})),
            ToolDef::Other(json!({"type": "bash_20250124", "name": "lookup"})),
        ]),
        ..Default::default()
    };

    // Act
    let before = gemini_drop_count("tool_def_unnamed");
    let mut body = Value::Null;
    let events = routectl_testkit::capture_events(|| body = wire_body(&req));
    let after = gemini_drop_count("tool_def_unnamed");

    // Assert
    assert_warned(&events, "skipping tool def with no usable function name");
    let wire = rendered(&body);
    assert!(
        !wire.contains("file_search"),
        "the hosted-tool shape must not reach the wire: {wire}"
    );
    assert!(
        wire.contains("lookup"),
        "the named sibling declaration must survive: {wire}"
    );
    assert_eq!(after - before, 1, "one counted drop for the request");
}

/// The dependent `tool_choice` drop is a CONSEQUENCE of the declaration drop
/// above and must not be counted a second time -- one lost intent, one count.
#[test]
fn tool_choice_dropped_with_its_declarations_counts_only_the_declaration_drop() {
    // Arrange -- the only tool def is nameless AND a tool_choice forces it.
    use routectl_core::ToolDef;
    let req = ChatRequest {
        model: "gemini-2.5-pro".into(),
        messages: vec![make_user("go")].into(),
        tools: Some(vec![ToolDef::Other(json!({"type": "file_search"}))]),
        tool_choice: Some(json!("required")),
        ..Default::default()
    };

    // Act
    let before = gemini_drop_count("tool_def_unnamed");
    let mut body = Value::Null;
    let events = routectl_testkit::capture_events(|| body = wire_body(&req));
    let after = gemini_drop_count("tool_def_unnamed");

    // Assert
    assert_warned(
        &events,
        "no tool declarations survived; dropping tool_choice",
    );
    let wire = rendered(&body);
    assert!(
        !wire.contains("toolConfig") && !wire.contains("file_search"),
        "neither the tool nor a declaration-less toolConfig may reach the wire: {wire}"
    );
    assert_eq!(
        after - before,
        1,
        "the consequential tool_choice drop must not be counted a second time"
    );
}

/// POSITIVE CONTROL: an all-named tool array survives and counts nothing.
#[test]
fn named_tool_defs_survive_and_count_no_drop() {
    // Arrange
    use routectl_core::ToolDef;
    let req = ChatRequest {
        model: "gemini-2.5-pro".into(),
        messages: vec![make_user("go")].into(),
        tools: Some(vec![
            ToolDef::Other(json!({"type": "bash_20250124", "name": "lookup"})),
            chat_tool(json!({
                "type": "function",
                "function": {"name": "find", "parameters": {"type": "object"}}
            })),
        ]),
        ..Default::default()
    };

    // Act
    let before = gemini_drop_count("tool_def_unnamed");
    let body = wire_body(&req);
    let after = gemini_drop_count("tool_def_unnamed");

    // Assert
    let wire = rendered(&body);
    assert!(wire.contains("lookup") && wire.contains("find"), "{wire}");
    assert_eq!(after - before, 0);
}

/// A function-shaped `ToolDef::Other` built without the `ToolDef`
/// deserializer has no top-level `name`, so it is an unnamed tool def here:
/// dropped and counted once, beside a named sibling that survives.
#[test]
fn a_function_shaped_other_tool_counts_as_tool_def_unnamed() {
    // Arrange
    use routectl_core::ToolDef;
    let req = ChatRequest {
        model: "gemini-2.5-pro".into(),
        messages: vec![make_user("go")].into(),
        tools: Some(vec![
            ToolDef::Other(json!({
                "type": "function",
                "function": {"name": "marker_chat_shaped", "parameters": {"type": "object"}}
            })),
            ToolDef::Other(json!({"type": "bash_20250124", "name": "lookup"})),
        ]),
        ..Default::default()
    };

    // Act
    let before = gemini_drop_count("tool_def_unnamed");
    let mut body = Value::Null;
    let events = routectl_testkit::capture_events(|| body = wire_body(&req));
    let after = gemini_drop_count("tool_def_unnamed");

    // Assert
    assert_warned(&events, "skipping tool def with no usable function name");
    let wire = rendered(&body);
    assert!(
        !wire.contains("marker_chat_shaped"),
        "the function-shaped Other must not reach the wire: {wire}"
    );
    assert!(wire.contains("lookup"), "{wire}");
    assert_eq!(after - before, 1, "one counted drop for the request");
}

/// Every provider-run search tool, Anthropic's named one included, stays off
/// the wire under its own class, once per request; a function the client runs
/// itself goes out even when it has the same name.
#[test]
fn a_gemini_hosted_web_search_withhold_counts_once() {
    // Arrange
    use routectl_core::ToolDef;
    let hosted = [
        json!({"type": "web_search"}),
        json!({"type": "web_search_preview"}),
        json!({"type": "web_search_20250305", "name": "web_search", "max_uses": 8}),
        json!({"type": "web_search_20260209", "name": "web_search"}),
    ];
    let own = chat_tool(json!({
        "type": "function",
        "function": {"name": "web_search", "parameters": {"type": "object"}}
    }));
    let searches = || hosted.iter().cloned().map(ToolDef::Other);
    let rows: [(&str, Vec<ToolDef>, Value, u64); 3] = [
        ("alone", searches().collect(), Value::Null, 1),
        (
            "beside the client's own",
            searches().chain([own.clone()]).collect(),
            json!(["web_search"]),
            1,
        ),
        ("the client's own", vec![own], json!(["web_search"]), 0),
    ];
    for (name, tools, declared, drops) in rows {
        let req = ChatRequest {
            tools: Some(tools),
            ..base_req()
        };

        // Act
        let before =
            ["hosted_web_search_unrepresentable", "tool_def_unnamed"].map(gemini_drop_count);
        let body = wire_body(&req);
        let after =
            ["hosted_web_search_unrepresentable", "tool_def_unnamed"].map(gemini_drop_count);

        // Assert
        let names: Option<Value> = body.pointer("/tools/0/functionDeclarations").map(|sent| {
            sent.as_array()
                .expect("an array")
                .iter()
                .map(|tool| tool["name"].clone())
                .collect()
        });
        assert_eq!(names.unwrap_or_default(), declared, "{name}: {body}");
        assert_eq!(
            [after[0] - before[0], after[1] - before[1]],
            [drops, 0],
            "{name}"
        );
    }
}

/// A Chat function the `ToolDef` deserializer parsed.
fn chat_tool(v: Value) -> routectl_core::ToolDef {
    serde_json::from_value(v).expect("a tool")
}

// ---------------------------------------------------------------------------
// response_format_unrepresentable
// ---------------------------------------------------------------------------

#[test]
fn unrecognized_response_format_drop_bumps_the_counter_once_per_request() {
    // Arrange -- an unmodeled structured-output mode, with a max_tokens knob
    // so the body still carries a generationConfig for the sibling assertion.
    let req = ChatRequest {
        response_format: Some(json!({"type": "grammar", "grammar": "root ::= digit+"})),
        max_tokens: Some(256),
        ..base_req()
    };

    // Act
    let before = gemini_drop_count("response_format_unrepresentable");
    let mut body = Value::Null;
    let events = routectl_testkit::capture_events(|| body = wire_body(&req));
    let after = gemini_drop_count("response_format_unrepresentable");

    // Assert
    assert_warned(&events, "unrecognized response_format shape");
    let wire = rendered(&body);
    assert!(
        !wire.contains("grammar") && !wire.contains("responseMimeType"),
        "no guessed mime and no smuggled grammar may reach the wire: {wire}"
    );
    assert!(
        wire.contains("maxOutputTokens"),
        "the representable sibling knob must survive: {wire}"
    );
    assert_eq!(after - before, 1, "one counted drop for the request");
}

/// POSITIVE CONTROL: `json_object` -- the representable sibling shape -- maps
/// onto `responseMimeType` and counts nothing.
#[test]
fn json_object_response_format_survives_and_counts_no_drop() {
    // Arrange
    let req = ChatRequest {
        response_format: Some(json!({"type": "json_object"})),
        ..base_req()
    };

    // Act
    let before = gemini_drop_count("response_format_unrepresentable");
    let body = wire_body(&req);
    let after = gemini_drop_count("response_format_unrepresentable");

    // Assert
    let wire = rendered(&body);
    assert!(
        wire.contains("application/json"),
        "json_object must map onto responseMimeType: {wire}"
    );
    assert_eq!(after - before, 0);
}

// ---------------------------------------------------------------------------
// schema_keyword_unsupported
// ---------------------------------------------------------------------------

#[test]
fn schema_keyword_drop_bumps_the_counter_once_per_request() {
    // Arrange -- a pydantic-shaped tool schema whose `additionalProperties` is
    // a constraint Gemini's Schema proto cannot carry, beside a `type`,
    // `properties` and a mergeable `allOf` that translate fine.
    use routectl_core::{CustomTool, ToolDef};
    let req = ChatRequest {
        model: "gemini-2.5-pro".into(),
        messages: vec![make_user("go")].into(),
        tools: Some(vec![ToolDef::Custom(CustomTool {
            name: "calc".into(),
            description: None,
            input_schema: json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "op": {"allOf": [{"type": "string"}]},
                    "n": {"type": "integer"}
                }
            }),
            cache_control: None,
            defer_loading: None,
            strict: None,
            type_tag: None,
            extras: serde_json::Map::new(),
            chat_function: None,
        })]),
        ..Default::default()
    };

    // Act
    let before = gemini_drop_count("schema_keyword_unsupported");
    let mut body = Value::Null;
    let events = routectl_testkit::capture_events(|| body = wire_body(&req));
    let after = gemini_drop_count("schema_keyword_unsupported");

    // Assert
    assert_debug_once(&events, "dropping JSON Schema keywords");
    let wire = rendered(&body);
    assert!(
        !wire.contains("additionalProperties") && !wire.contains("allOf"),
        "the unsupported keywords must not reach the wire: {wire}"
    );
    assert!(
        wire.contains("INTEGER") && wire.contains("STRING") && wire.contains("calc"),
        "the translatable part of the schema, allOf branch included, must survive: {wire}"
    );
    assert_eq!(after - before, 1, "one counted drop for the request");
}

/// POSITIVE CONTROL: a schema built only from keywords Gemini DOES accept
/// reaches the wire whole, warns nothing, and counts nothing -- proving the
/// assertion above is tied to the unsupported keywords, not to any schema.
#[test]
fn gemini_subset_schema_survives_and_counts_no_drop() {
    // Arrange
    use routectl_core::{CustomTool, ToolDef};
    let req = ChatRequest {
        model: "gemini-2.5-pro".into(),
        messages: vec![make_user("go")].into(),
        tools: Some(vec![ToolDef::Custom(CustomTool {
            name: "calc".into(),
            description: Some("adds".into()),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "when": {"type": "string", "format": "date-time"},
                    "n": {"type": "integer", "enum": ["1", "2"]}
                },
                "required": ["n"]
            }),
            cache_control: None,
            defer_loading: None,
            strict: None,
            type_tag: None,
            extras: serde_json::Map::new(),
            chat_function: None,
        })]),
        ..Default::default()
    };

    // Act
    let before = gemini_drop_count("schema_keyword_unsupported");
    let mut body = Value::Null;
    let events = routectl_testkit::capture_events(|| body = wire_body(&req));
    let after = gemini_drop_count("schema_keyword_unsupported");

    // Assert
    let wire = rendered(&body);
    assert!(
        wire.contains("date-time") && wire.contains("STRING") && wire.contains("INTEGER"),
        "a subset-legal schema must reach the wire whole: {wire}"
    );
    assert!(
        !events.iter().any(|e| e.level == tracing::Level::WARN
            || e.message.contains("dropping JSON Schema keywords")),
        "a subset-legal schema must not warn or report a keyword drop: {events:?}"
    );
    assert_eq!(after - before, 0, "nothing was lost, nothing counted");
}

/// An unsupported `format` is a constraint loss on the same class -- the
/// counter must not be blind to it just because no keyword was stripped.
#[test]
fn unsupported_format_reports_a_drop() {
    // Arrange
    let (cleaned, dropped) =
        crate::gemini::schema::clean_schema_alone(&json!({"type": "string", "format": "uri"}))
            .expect("within the ceilings");

    // Assert
    assert!(
        cleaned.get("format").is_none(),
        "an unsupported format is stripped"
    );
    assert!(dropped, "stripping a caller format is a reported loss");
}

/// A supported `format` is renormalized, not lost, so it must NOT report.
#[test]
fn supported_format_reports_no_drop() {
    // Arrange
    let (cleaned, dropped) = crate::gemini::schema::clean_schema_alone(
        &json!({"type": "string", "format": "date-time"}),
    )
    .expect("within the ceilings");

    // Assert
    assert_eq!(cleaned["format"], "date-time");
    assert!(!dropped, "a surviving format is not a loss");
}

/// Each constraint keyword the proto rejects reports, individually.
#[test]
fn unsupported_keywords_report_a_drop() {
    for keyword in ["additionalProperties", "not", "const", "patternProperties"] {
        // Arrange
        let schema = json!({"type": "object", keyword: json!(false)});

        // Act
        let (cleaned, dropped) =
            crate::gemini::schema::clean_schema_alone(&schema).expect("within the ceilings");

        // Assert
        assert!(cleaned.get(keyword).is_none(), "{keyword} must be stripped");
        assert!(dropped, "stripping {keyword} loses a caller constraint");
    }
}

/// `$schema` and the `$defs`/`definitions` containers are metadata and a ref
/// sidecar whose targets already reach the wire inlined, so stripping them
/// loses nothing and must NOT report -- the paired positive control proving
/// the assertion above is not just "any strip reports".
#[test]
fn structural_keyword_strips_report_no_drop() {
    // Arrange -- a resolvable ref, so the def's shape survives inlined.
    let schema = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "$defs": {"Inner": {"type": "string"}},
        "properties": {"a": {"$ref": "#/$defs/Inner"}}
    });

    // Act
    let (cleaned, dropped) =
        crate::gemini::schema::clean_schema_alone(&schema).expect("within the ceilings");

    // Assert
    assert!(cleaned.get("$schema").is_none());
    assert!(cleaned.get("$defs").is_none());
    assert_eq!(
        cleaned["properties"]["a"]["type"], "STRING",
        "the def's shape must survive inlined: {cleaned}"
    );
    assert!(
        !dropped,
        "metadata and an inlined ref sidecar lose nothing: {cleaned}"
    );
}

/// An UNRESOLVABLE ref degrades to an unconstrained schema -- the caller's
/// shape is genuinely gone, so this one does report.
#[test]
fn unresolvable_ref_reports_a_drop() {
    // Arrange -- no `$defs` backs the pointer.
    let schema = json!({"type": "object", "properties": {"a": {"$ref": "#/$defs/Missing"}}});

    // Act
    let (cleaned, dropped) =
        crate::gemini::schema::clean_schema_alone(&schema).expect("within the ceilings");

    // Assert
    assert!(
        cleaned["properties"]["a"].get("$ref").is_none(),
        "the unresolvable ref must not reach the wire: {cleaned}"
    );
    assert!(dropped, "a degraded ref loses the caller's nested shape");
}

/// An `allOf` whose branches disagree cannot be merged into one Gemini schema,
/// so its contents are dropped and the loss is counted, once per request.
#[test]
fn all_of_conflict_reports_a_drop() {
    // Arrange
    let (cleaned, dropped) = crate::gemini::schema::clean_schema_alone(&json!({
        "type": "object",
        "allOf": [{"type": "string"}]
    }))
    .expect("within the ceilings");

    // Assert
    assert!(
        cleaned.get("allOf").is_none(),
        "allOf never reaches the wire"
    );
    assert_eq!(cleaned["type"], "OBJECT", "the parent's own keys survive");
    assert!(
        dropped,
        "an abandoned allOf loses the branches' constraints"
    );
}

/// POSITIVE CONTROL: an `allOf` that merges cleanly loses nothing.
#[test]
fn mergeable_all_of_reports_no_drop() {
    // Arrange
    let (cleaned, dropped) = crate::gemini::schema::clean_schema_alone(&json!({
        "allOf": [{"type": "object", "properties": {"a": {"type": "string"}}}]
    }))
    .expect("within the ceilings");

    // Assert
    assert_eq!(cleaned["properties"]["a"]["type"], "STRING");
    assert!(
        !dropped,
        "a merged allOf is renormalized, not lost: {cleaned}"
    );
}

/// A `required` entry naming no declared property cannot reach Gemini; removing
/// it means the model is no longer told the field is mandatory.
#[test]
fn required_naming_a_missing_property_reports_a_drop() {
    // Arrange
    let req = tool_request(json!({
        "type": "object",
        "properties": {"a": {"type": "string"}},
        "required": ["a", "ghost"]
    }));

    // Act
    let before = gemini_drop_count("schema_keyword_unsupported");
    let mut body = Value::Null;
    let events = routectl_testkit::capture_events(|| body = wire_body(&req));
    let after = gemini_drop_count("schema_keyword_unsupported");

    // Assert
    assert_debug_once(&events, "dropping JSON Schema keywords");
    let wire = rendered(&body);
    assert!(
        !wire.contains("ghost") && wire.contains("\"required\":[\"a\"]"),
        "the dangling name must be filtered and the valid one kept: {wire}"
    );
    assert_eq!(after - before, 1, "one counted drop for the request");
}

fn tool_request(input_schema: Value) -> ChatRequest {
    use routectl_core::{CustomTool, ToolDef};
    ChatRequest {
        model: "gemini-2.5-pro".into(),
        messages: vec![make_user("go")].into(),
        tools: Some(vec![ToolDef::Custom(CustomTool {
            name: "calc".into(),
            description: None,
            input_schema,
            cache_control: None,
            defer_loading: None,
            strict: None,
            type_tag: None,
            extras: serde_json::Map::new(),
            chat_function: None,
        })]),
        ..Default::default()
    }
}

const CEILING_MARKER: &str = "CallerChosenName";

/// A `$ref` chain whose leaf sits `MAX_SCHEMA_DEPTH + 1` schema levels down
/// (the root is level one, each def one more). The def names carry
/// [`CEILING_MARKER`] so a leak into the log is detectable.
fn over_depth_schema() -> Value {
    let hops = crate::gemini::schema::MAX_SCHEMA_DEPTH - 1;
    let mut defs = serde_json::Map::new();
    for i in 0..hops {
        defs.insert(
            format!("{CEILING_MARKER}{i}"),
            json!({"$ref": format!("#/$defs/{CEILING_MARKER}{}", i + 1)}),
        );
    }
    defs.insert(format!("{CEILING_MARKER}{hops}"), json!({"type": "string"}));
    json!({"$ref": format!("#/$defs/{CEILING_MARKER}0"), "$defs": Value::Object(defs)})
}

/// More cleaned nodes than the node ceiling allows, under caller-chosen
/// property names carrying [`CEILING_MARKER`].
fn over_node_schema() -> Value {
    let properties: serde_json::Map<String, Value> = (0..=crate::gemini::schema::MAX_SCHEMA_NODES)
        .map(|i| (format!("{CEILING_MARKER}{i}"), json!({"type": "string"})))
        .collect();
    json!({"type": "object", "properties": Value::Object(properties)})
}

/// One def carrying `literal_len` bytes of description, referenced from
/// `sites` properties: few nodes, many emitted bytes. Every name carries
/// [`CEILING_MARKER`].
fn shared_literal_schema(literal_len: usize, sites: usize) -> Value {
    let def = format!("{CEILING_MARKER}Big");
    let properties: serde_json::Map<String, Value> = (0..sites)
        .map(|i| {
            (
                format!("{CEILING_MARKER}{i}"),
                json!({"$ref": format!("#/$defs/{def}")}),
            )
        })
        .collect();
    json!({
        "type": "object",
        "properties": Value::Object(properties),
        "$defs": {def: {"description": "x".repeat(literal_len)}}
    })
}

fn assert_ceiling_refusal(
    outcome: &routectl_core::Result<Value>,
    events: &[routectl_testkit::CapturedEvent],
    surface: &str,
    limit: &str,
    max: usize,
) {
    assert!(
        matches!(outcome, Err(routectl_core::Error::NormalizeRequest(provider, ..)) if provider == "gemini:test"),
        "an over-ceiling schema must refuse the request, not truncate it: {outcome:?}"
    );
    assert_eq!(
        outcome
            .as_ref()
            .err()
            .and_then(routectl_core::Error::refusal_reason),
        Some(routectl_core::RefusalReason::GeminiSeed)
    );
    let refusals: Vec<_> = events
        .iter()
        .filter(|e| e.level == tracing::Level::WARN && e.message.contains("cleaning ceiling"))
        .collect();
    assert_eq!(refusals.len(), 1, "exactly one refusal WARN: {events:?}");
    let warn = refusals[0];
    assert_eq!(warn.field("provider"), Some("gemini:test"));
    assert_eq!(warn.field("surface"), Some(surface));
    assert_eq!(warn.field("limit"), Some(limit));
    assert_eq!(warn.field("max"), Some(max.to_string().as_str()));
    let logged = format!("{events:?}");
    assert!(
        !logged.contains(CEILING_MARKER),
        "no caller schema content may reach the log: {logged}"
    );
}

#[test]
fn over_depth_tool_schema_refuses_the_request_and_still_flushes_the_tally() {
    // Arrange -- a first tool that drops a keyword (raising the tally flag),
    // then a second whose schema is over the depth ceiling.
    use routectl_core::{CustomTool, ToolDef};
    let tool = |name: &str, input_schema: Value| {
        ToolDef::Custom(CustomTool {
            name: name.into(),
            description: None,
            input_schema,
            cache_control: None,
            defer_loading: None,
            strict: None,
            type_tag: None,
            extras: serde_json::Map::new(),
            chat_function: None,
        })
    };
    let req = ChatRequest {
        model: "gemini-2.5-pro".into(),
        messages: vec![make_user("go")].into(),
        tools: Some(vec![
            tool(
                "first",
                json!({"type": "object", "additionalProperties": false}),
            ),
            tool("second", over_depth_schema()),
        ]),
        ..Default::default()
    };

    // Act
    let before = gemini_drop_count("schema_keyword_unsupported");
    let mut outcome = Ok(Value::Null);
    let events = routectl_testkit::capture_events(|| outcome = provider_body("gemini:test", &req));
    let after = gemini_drop_count("schema_keyword_unsupported");

    // Assert
    assert_ceiling_refusal(
        &outcome,
        &events,
        "tool",
        "depth",
        crate::gemini::schema::MAX_SCHEMA_DEPTH,
    );
    assert_eq!(
        after - before,
        1,
        "the tally flushes on the refusal arm, counting the drop made before it"
    );
}

#[test]
fn over_node_response_format_schema_refuses_the_request() {
    // Arrange
    let req = ChatRequest {
        model: "gemini-2.5-pro".into(),
        messages: vec![make_user("go")].into(),
        response_format: Some(json!({
            "type": "json_schema",
            "json_schema": {"schema": over_node_schema()}
        })),
        ..Default::default()
    };

    // Act
    let mut outcome = Ok(Value::Null);
    let events = routectl_testkit::capture_events(|| outcome = provider_body("gemini:test", &req));

    // Assert
    assert_ceiling_refusal(
        &outcome,
        &events,
        "response_format",
        "nodes",
        crate::gemini::schema::MAX_SCHEMA_NODES,
    );
}

#[test]
fn over_byte_tool_schema_refuses_the_request_without_logging_schema_text() {
    // Arrange -- 5 x 2 MiB emitted from one def, against an 8 MiB ceiling.
    let req = tool_request(shared_literal_schema(2 * 1024 * 1024, 5));

    // Act
    let mut outcome = Ok(Value::Null);
    let events = routectl_testkit::capture_events(|| outcome = provider_body("gemini:test", &req));

    // Assert
    assert_ceiling_refusal(
        &outcome,
        &events,
        "tool",
        "bytes",
        crate::gemini::schema::MAX_SCHEMA_BYTES,
    );
}

#[test]
fn shared_literal_schema_under_the_byte_ceiling_is_not_refused() {
    // Arrange -- same shape as the refusal above, 3 sites instead of 5.
    let req = tool_request(shared_literal_schema(2 * 1024 * 1024, 3));

    // Act
    let outcome = provider_body("gemini:test", &req);

    // Assert
    assert!(
        outcome.is_ok(),
        "a schema under the byte ceiling is served: {outcome:?}"
    );
}

/// `count` tools, each carrying the same schema.
fn many_tool_request(count: usize, schema: &Value) -> ChatRequest {
    use routectl_core::{CustomTool, ToolDef};
    let tools = (0..count)
        .map(|i| {
            ToolDef::Custom(CustomTool {
                name: format!("tool{i}"),
                description: None,
                input_schema: schema.clone(),
                cache_control: None,
                defer_loading: None,
                strict: None,
                type_tag: None,
                extras: serde_json::Map::new(),
                chat_function: None,
            })
        })
        .collect();
    ChatRequest {
        model: "gemini-2.5-pro".into(),
        messages: vec![make_user("go")].into(),
        tools: Some(tools),
        ..Default::default()
    }
}

fn described_schema(len: usize) -> Value {
    json!({"type": "object", "description": "x".repeat(len)})
}

#[test]
fn many_tools_each_under_the_ceiling_are_refused_as_a_request_on_nodes() {
    // Arrange -- 3,500 nodes per tool: each is far under 10,000, three are not.
    let schema = json!({
        "type": "object",
        "properties": (0..3_499)
            .map(|i| (format!("{CEILING_MARKER}{i}"), json!({"type": "string"})))
            .collect::<serde_json::Map<_, _>>()
    });
    let refused = many_tool_request(3, &schema);
    let control = many_tool_request(2, &schema);

    // Act
    let mut outcome = Ok(Value::Null);
    let events =
        routectl_testkit::capture_events(|| outcome = provider_body("gemini:test", &refused));
    let control_outcome = provider_body("gemini:test", &control);

    // Assert
    assert_ceiling_refusal(
        &outcome,
        &events,
        "tool",
        "nodes",
        crate::gemini::schema::MAX_SCHEMA_NODES,
    );
    assert!(
        control_outcome.is_ok(),
        "two such tools fit the request budget: {control_outcome:?}"
    );
}

#[test]
fn many_tools_each_under_the_ceiling_are_refused_as_a_request_on_bytes() {
    // Arrange -- 3 MiB per tool against an 8 MiB request budget.
    let schema = described_schema(3 * 1024 * 1024);
    let refused = many_tool_request(3, &schema);
    let control = many_tool_request(2, &schema);

    // Act
    let mut outcome = Ok(Value::Null);
    let events =
        routectl_testkit::capture_events(|| outcome = provider_body("gemini:test", &refused));
    let control_outcome = provider_body("gemini:test", &control);

    // Assert
    assert_ceiling_refusal(
        &outcome,
        &events,
        "tool",
        "bytes",
        crate::gemini::schema::MAX_SCHEMA_BYTES,
    );
    assert!(
        control_outcome.is_ok(),
        "two such tools fit the request budget: {control_outcome:?}"
    );
}

#[test]
fn response_format_and_tools_draw_on_one_budget() {
    // Arrange -- a 5 MiB tool schema, then a 4 MiB response schema.
    let with_response = |tool_len: usize, response_len: usize| ChatRequest {
        response_format: Some(json!({
            "type": "json_schema",
            "json_schema": {"schema": described_schema(response_len)}
        })),
        ..many_tool_request(1, &described_schema(tool_len))
    };
    let refused = with_response(5 * 1024 * 1024, 4 * 1024 * 1024);
    let control = with_response(3 * 1024 * 1024, 4 * 1024 * 1024);

    // Act
    let mut outcome = Ok(Value::Null);
    let events =
        routectl_testkit::capture_events(|| outcome = provider_body("gemini:test", &refused));
    let control_outcome = provider_body("gemini:test", &control);

    // Assert
    assert_ceiling_refusal(
        &outcome,
        &events,
        "response_format",
        "bytes",
        crate::gemini::schema::MAX_SCHEMA_BYTES,
    );
    assert!(
        control_outcome.is_ok(),
        "the same two schemas fit when the tool is smaller: {control_outcome:?}"
    );
}

/// POSITIVE CONTROL: a request whose schema sits at the ceilings is not
/// refused, so the refusals above are tied to the ceiling and not to any
/// large schema.
#[test]
fn schema_at_the_ceilings_is_not_refused() {
    // Arrange
    let mut at_depth = over_depth_schema();
    let defs = at_depth["$defs"].as_object_mut().expect("defs");
    let over_leaf = format!(
        "{CEILING_MARKER}{}",
        crate::gemini::schema::MAX_SCHEMA_DEPTH - 1
    );
    defs.remove(&over_leaf);
    let leaf = format!(
        "{CEILING_MARKER}{}",
        crate::gemini::schema::MAX_SCHEMA_DEPTH - 2
    );
    defs.insert(leaf, json!({"type": "string"}));

    // Act
    let outcome = provider_body("gemini:test", &tool_request(at_depth));

    // Assert
    assert!(
        outcome.is_ok(),
        "a schema within the ceilings is served: {outcome:?}"
    );
}

// ---------------------------------------------------------------------------
// cache_control_unsupported
// ---------------------------------------------------------------------------

#[test]
fn cache_control_drop_bumps_the_counter_once_per_request() {
    // Arrange -- a marked text part beside an unmarked one.
    let marked = ContentPart::Known(KnownContentPart::Text {
        text: "cache me".into(),
        citations: None,
        cache_control: Some(CacheControl::ephemeral_5m()),
        extras: serde_json::Map::new(),
    });
    let req = req_with_part_beside_text(marked, "plain sibling");

    // Act
    let before = gemini_drop_count("cache_control_unsupported");
    let mut body = Value::Null;
    let events = routectl_testkit::capture_events(|| body = wire_body(&req));
    let after = gemini_drop_count("cache_control_unsupported");

    // Assert
    assert_debug_once(&events, "cache_control dropped");
    let wire = rendered(&body);
    assert!(
        !wire.contains("cache_control") && !wire.contains("ephemeral"),
        "the marker must not survive into the emitted body by any path: {wire}"
    );
    assert!(
        wire.contains("cache me") && wire.contains("plain sibling"),
        "both texts must still reach the wire; only the marker is dropped: {wire}"
    );
    assert_eq!(after - before, 1, "one counted drop for the request");
}

/// POSITIVE CONTROL: an unmarked request warns nothing and counts nothing,
/// proving the warning above is tied to the marker.
#[test]
fn unmarked_request_counts_no_cache_control_drop() {
    // Arrange
    let req = base_req();

    // Act
    let before = gemini_drop_count("cache_control_unsupported");
    let mut body = Value::Null;
    let events = routectl_testkit::capture_events(|| body = wire_body(&req));
    let after = gemini_drop_count("cache_control_unsupported");

    // Assert
    assert!(rendered(&body).contains("hello"));
    assert!(
        !events
            .iter()
            .any(|e| e.message.contains("cache_control dropped")),
        "an unmarked request must not trip the marker warning: {events:?}"
    );
    assert_eq!(after - before, 0);
}

// ---------------------------------------------------------------------------
// reasoning_effort_unrecognized
// ---------------------------------------------------------------------------

/// A gemini-3 request (the thinkingLevel arm) carrying `reasoning.effort`.
fn req_with_effort(effort: &str) -> ChatRequest {
    ChatRequest {
        model: "gemini-3-pro-preview".into(),
        messages: vec![make_user("hi")].into(),
        reasoning: Some(routectl_core::ReasoningConfig {
            effort: Some(effort.to_string()),
            ..Default::default()
        }),
        ..Default::default()
    }
}

#[test]
fn unrecognized_reasoning_effort_drop_bumps_the_counter_once() {
    // Arrange: a token outside the canonical effort vocabulary.
    let req = req_with_effort("turbo");

    // Act
    let before = gemini_drop_count("reasoning_effort_unrecognized");
    let mut body = Value::Null;
    let events = routectl_testkit::capture_events(|| body = wire_body(&req));
    let after = gemini_drop_count("reasoning_effort_unrecognized");

    // Assert 1: the diagnostic fired.
    assert_warned(&events, "dropping an unrecognized reasoning effort token");

    // Assert 2: no thinkingLevel reached the emitted wire value. Asserting on
    // the serialized body rather than the typed config is what would catch the
    // token riding along inside the thinkingConfig object.
    let wire = rendered(&body);
    assert!(
        !wire.contains("thinkingLevel") && !wire.contains("turbo"),
        "an unmappable effort must leave no level on the wire: {wire}"
    );

    // Assert 3: positive control -- the turn itself still ships.
    assert!(wire.contains("hi"), "the request must survive: {wire}");

    assert_eq!(after - before, 1, "one counted drop for the request");
}

#[test]
fn a_recognized_reasoning_effort_maps_to_a_level_and_counts_no_drop() {
    // The paired positive control for the test above: a token IN the
    // vocabulary must reach the wire as a level and count nothing.
    let req = req_with_effort("high");

    let before = gemini_drop_count("reasoning_effort_unrecognized");
    let mut body = Value::Null;
    let events = routectl_testkit::capture_events(|| body = wire_body(&req));
    let after = gemini_drop_count("reasoning_effort_unrecognized");

    let wire = rendered(&body);
    assert!(
        wire.contains("thinkingLevel") && wire.contains("high"),
        "a recognized effort must ship as a level: {wire}"
    );
    assert!(
        !events
            .iter()
            .any(|e| e.message.contains("unrecognized reasoning effort")),
        "a representable effort must not warn, got: {events:?}"
    );
    assert_eq!(after - before, 0, "no drop for a representable effort");
}

// ---------------------------------------------------------------------------
// The policy-action vocabulary on this lane. A managed-key override refusal is
// a POLICY ACTION, not a drop: the upstream would accept the colliding value
// and routectl refuses it to keep its own assembled body authoritative.
// ---------------------------------------------------------------------------

/// The `(gemini, <class>)` policy-action counter, read back through the public
/// snapshot.
fn gemini_policy_action_count(class: &str) -> u64 {
    crate::translation_drop_metrics::translation_policy_action_snapshot()
        .into_iter()
        .find(|e| e.lane == "gemini" && e.policy_class == class)
        .map_or(0, |e| e.action_count)
}

#[test]
fn payload_extras_managed_key_override_bumps_the_policy_action_counter_once() {
    // Arrange -- two managed keys in one request, so the ONCE-per-request
    // contract is what the delta proves rather than a coincidence of one key.
    let req = base_req();
    let extras = json!({
        "generationConfig": {"temperature": 9.9},
        "contents": "client-clobber",
        "safetySettings": [{"category": "HARM_CATEGORY_HATE_SPEECH"}],
    });

    let before = gemini_policy_action_count("provider_extra_managed_key_conflict");
    let drops_before = gemini_drop_count("provider_extra_managed_key_conflict");
    let mut body = Value::Null;
    let events =
        routectl_testkit::capture_events(|| body = normalize_body("gemini:test", &req, &extras));
    let after = gemini_policy_action_count("provider_extra_managed_key_conflict");
    let drops_after = gemini_drop_count("provider_extra_managed_key_conflict");

    // Assert 1: the refusal is declared at WARN, once per colliding key.
    assert!(
        events.iter().any(|e| e
            .message
            .contains("attempted to override routectl-managed key")),
        "the refusal must warn, got: {events:?}"
    );

    // Assert 2: the assembled value survives and the override never lands.
    let wire = rendered(&body);
    assert!(
        !wire.contains("client-clobber") && !wire.contains("9.9"),
        "no managed-key override may reach the wire: {wire}"
    );

    // Assert 3: a non-managed sibling still merges, so the guard is scoped.
    assert!(
        body.get("safetySettings").is_some(),
        "a representable extra must still merge: {wire}"
    );

    assert_eq!(
        after - before,
        1,
        "two colliding keys in one request count ONE policy action"
    );
    assert_eq!(
        drops_after, drops_before,
        "a policy action must not reach the drop vocabulary; the two are disjoint"
    );
}

#[test]
fn payload_extras_with_no_managed_key_counts_no_policy_action() {
    // The paired positive control: without a collision the guard must not
    // fire, so the counter above measures the refusal and not the merge.
    let req = base_req();
    let extras = json!({"safetySettings": [{"category": "HARM_CATEGORY_HATE_SPEECH"}]});

    let before = gemini_policy_action_count("provider_extra_managed_key_conflict");
    let mut body = Value::Null;
    let events =
        routectl_testkit::capture_events(|| body = normalize_body("gemini:test", &req, &extras));
    let after = gemini_policy_action_count("provider_extra_managed_key_conflict");

    assert!(
        body.get("safetySettings").is_some(),
        "the non-managed extra must merge: {}",
        rendered(&body)
    );
    assert!(
        !events.iter().any(|e| e
            .message
            .contains("attempted to override routectl-managed key")),
        "no collision must warn, got: {events:?}"
    );
    assert_eq!(after - before, 0, "no refusal, no policy action");
}

// ---------------------------------------------------------------------------
// thinking_type_unrepresentable
// ---------------------------------------------------------------------------

#[test]
fn an_unmodeled_thinking_type_counts_one_gemini_drop() {
    for (row, carrier, expected) in crate::translation_drop_metrics::thinking_carrier_rows() {
        // Arrange
        let mut req = ChatRequest {
            model: "gemini-2.5-pro".into(),
            messages: vec![make_user("hi")].into(),
            ..Default::default()
        };
        req.routectl_internal.anthropic_thinking = carrier;
        let before = gemini_drop_count("thinking_type_unrepresentable");

        // Act
        let wire = rendered(&wire_body(&req));
        let after = gemini_drop_count("thinking_type_unrepresentable");

        // Assert
        let unmodeled = crate::translation_drop_metrics::UNMODELED_THINKING_TYPE;
        assert!(!wire.contains(unmodeled), "{row}: {wire}");
        assert!(wire.contains("hi"), "{row}: the turn ships: {wire}");
        assert_eq!(after - before, expected, "{row}");
    }
}

/// A system-role turn's text reaches `systemInstruction`, which carries text
/// only, so its image is counted lost once per request.
#[test]
fn a_non_text_system_part_is_counted_on_the_gemini_lane() {
    let class = "system_part_unrepresentable";
    let req = ChatRequest {
        model: "gemini-2.5-pro".into(),
        messages: vec![
            Message {
                refusal: None,
                role: Role::System,
                content: MessageContent::Parts(vec![
                    ContentPart::Known(KnownContentPart::Text {
                        text: "match this".into(),
                        citations: None,
                        cache_control: None,
                        extras: serde_json::Map::new(),
                    }),
                    ContentPart::Known(KnownContentPart::ImageUrl {
                        image_url: json!({"url": "data:image/png;base64,AAAA"}),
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
            user_with_parts(vec![ContentPart::Known(KnownContentPart::Text {
                text: "hi".into(),
                citations: None,
                cache_control: None,
                extras: serde_json::Map::new(),
            })]),
        ]
        .into(),
        ..Default::default()
    };

    let before = gemini_drop_count(class);
    let body = wire_body(&req);
    let after = gemini_drop_count(class);

    assert_eq!(after - before, 1);
    assert_eq!(
        body["systemInstruction"]["parts"][0]["text"],
        json!("match this")
    );
    assert!(!body.to_string().contains("AAAA"), "{body}");
}

// ---------------------------------------------------------------------------
// Plain-text prior-turn reasoning
// ---------------------------------------------------------------------------

/// Three assistant turns of plain reasoning are one drop per request on the
/// gemini lane, declared at each client index under the client's keys, and
/// absent from the body.
#[test]
fn plain_text_history_reasoning_counts_once_and_is_declared_on_the_gemini_lane() {
    use crate::plaintext_reasoning::test_support as plain;

    // Arrange
    let (req, tap) = plain::tapped(&plain::chat_request_with_plain_reasoning("gemini-2.5-pro"));

    // Act
    let before = plain::drop_count(LANE);
    let body = wire_body(&req);
    let after = plain::drop_count(LANE);

    // Assert
    assert_eq!(after - before, 1);
    assert_eq!(
        plain::reasoning_slot_strips(&tap),
        plain::expected_strip_paths()
    );
    let rendered = rendered(&body);
    assert!(!rendered.contains(plain::PLAIN_THOUGHT), "{rendered}");
    assert_eq!(body["contents"].as_array().map(Vec::len), Some(7));
}

#[test]
fn signed_history_reasoning_counts_no_plain_text_drop_on_the_gemini_lane() {
    use crate::plaintext_reasoning::test_support as plain;

    let req = plain::signed_only_request("gemini-2.5-pro");

    let body =
        crate::translation_drop_metrics::assert_lane_ran_uncounted(LANE, plain::CLASS, || {
            wire_body(&req)
        });

    assert!(rendered(&body).contains("answer"), "{body}");
}

/// Plain reasoning duplicated by a typed detail counts unless Gemini sends
/// the detail: one in another format is not sent, a Gemini one is.
#[test]
fn a_plain_value_duplicated_by_an_unsent_detail_counts_on_the_gemini_lane() {
    use crate::plaintext_reasoning::test_support as plain;
    use routectl_core::ReasoningDetailKind;

    let gemini = plain::detail(
        ReasoningDetailKind::Text,
        super::super::GEMINI_FORMAT,
        serde_json::json!({"thought_signature": "c2ln"}),
    );
    plain::assert_duplicate_rows(
        LANE,
        "gemini-2.5-pro",
        vec![
            (
                "anthropic text",
                vec![plain::unsigned_anthropic_text()],
                false,
            ),
            ("gemini text", vec![gemini.clone()], true),
            (
                "gemini text holding it only as its summary",
                vec![plain::summary_only(gemini)],
                false,
            ),
        ],
        wire_body,
    );
}
