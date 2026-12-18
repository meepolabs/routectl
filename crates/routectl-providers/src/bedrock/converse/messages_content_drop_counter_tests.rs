// The per-request `(bedrock-converse, <drop_class>)` counters behind the
// plain message-content representability drops: image source, image
// media_type, image_url, document source, document media_type, and the
// OpenAI-shape file part. Imports live in the host `messages_tests.rs` --
// do not add `use` lines here. Shared turn builders come from the
// image-policy and document-policy fragments.
//
// Each drop gets THREE assertions, not two: the WARN fired (through
// `capture_events`, on structured fields rather than rendered text), the
// dropped shape is ABSENT FROM THE EMITTED WIRE VALUE (the serialized
// request body, not merely the typed block vec -- a value can survive
// inside an opaque payload while the typed view looks clean), and a
// representable sibling SURVIVES in that same emitted value.

/// The current `(bedrock-converse, class)` drop count, read through the
/// same snapshot surface the router's doctor path reads.
fn converse_drop_count(class: &str) -> u64 {
    crate::translation_drop_metrics::translation_drop_snapshot()
        .into_iter()
        .find(|e| e.lane == "bedrock-converse" && e.drop_class == class)
        .map_or(0, |e| e.drop_count)
}

/// The EMITTED WIRE VALUE for `messages`: the translated blocks serialized
/// exactly as they ride to AWS. Assertions about a drop must run against
/// this, not against the typed vec -- an opaque `Other` block or a JSON
/// tool-result payload can carry a field the typed view never shows.
fn emitted_wire_value(messages: &[Message]) -> Value {
    let translated = build_messages(TEST_ID, messages).expect("translation must succeed");
    serde_json::to_value(&translated).expect("the Converse message vec must serialize")
}

/// Every `text` member appearing anywhere in the emitted wire value, so a
/// positive control can assert a representable sibling survived without
/// hard-coding the block's position.
fn wire_texts(wire: &Value) -> Vec<String> {
    let mut out = Vec::new();
    collect_string_members(wire, "text", &mut out);
    out
}

/// Recursively collect every string value stored under `key`.
fn collect_string_members(v: &Value, key: &str, out: &mut Vec<String>) {
    match v {
        Value::Object(map) => {
            for (k, child) in map {
                if k == key
                    && let Some(s) = child.as_str()
                {
                    out.push(s.to_string());
                }
                collect_string_members(child, key, out);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_string_members(item, key, out);
            }
        }
        _ => {}
    }
}

/// True when `needle` appears anywhere in the emitted wire value's JSON
/// text. Used for the absence assertion: the dropped payload must not ride
/// to the upstream under ANY key, including inside an opaque blob.
fn wire_contains(wire: &Value, needle: &str) -> bool {
    wire.to_string().contains(needle)
}

/// The three assertions for one content drop, plus the counter delta.
///
/// `dropped_payload` is a value unique to the part expected to drop, so
/// finding it anywhere in the emitted body means the drop never happened.
/// `sibling_text` is the representable part that must survive alongside.
fn assert_content_drop(
    class: &str,
    messages: &[Message],
    warn_needle: &str,
    dropped_payload: &str,
    sibling_text: &str,
) {
    // Arrange
    let before = converse_drop_count(class);

    // Act
    let mut wire = Value::Null;
    let events = capture_events(|| {
        wire = emitted_wire_value(messages);
    });
    let after = converse_drop_count(class);

    // Assert 1 -- the WARN fired, captured structurally.
    assert!(
        events
            .iter()
            .any(|e| e.level == tracing::Level::WARN && e.message.contains(warn_needle)),
        "the drop must stay observable through its WARN `{warn_needle}`; got: {events:?}"
    );

    // Assert 2 -- the dropped payload is absent from the EMITTED WIRE
    // VALUE, not merely from the typed block view. A warn plus a counter
    // that describe a removal the wire never performed is the overclaim
    // this assertion exists to refuse.
    assert!(
        !wire_contains(&wire, dropped_payload),
        "`{dropped_payload}` must not reach the upstream in any form; emitted body: {wire}"
    );

    // Assert 3 -- positive control: the representable sibling survived in
    // that same emitted value, proving the fixture would have shown the
    // payload had it ridden along.
    assert!(
        wire_texts(&wire).iter().any(|t| t == sibling_text),
        "the representable sibling `{sibling_text}` must survive the drop; emitted body: {wire}"
    );

    // The counter advances exactly once for the request.
    assert_eq!(
        after - before,
        1,
        "the `{class}` counter must advance by exactly one for this request"
    );
}

/// A url-shape image source is well-formed and unrepresentable on this JSON
/// wire, so the part drops while the anchor text ships.
#[test]
fn unrepresentable_image_source_bumps_the_drop_counter_once() {
    // Arrange
    let messages = vec![user_turn(vec![
        text_part("anchor-image-source"),
        image_part(json!({"type": "url", "url": "https://example.invalid/sentinel-src.png"})),
    ])];

    // Act / Assert
    assert_content_drop(
        "image_source_unrepresentable",
        &messages,
        "dropping non-base64 image source on Converse egress",
        "sentinel-src.png",
        "anchor-image-source",
    );
}

/// Two unrepresentable image sources in ONE request is one drop EVENT, not
/// two: the counter is flushed once per `build_messages` call, which is the
/// placement this assertion pins.
#[test]
fn two_unrepresentable_image_sources_bump_the_drop_counter_once() {
    // Arrange
    let messages = vec![user_turn(vec![
        text_part("anchor"),
        image_part(json!({"type": "url", "url": "https://example.invalid/a.png"})),
        image_part(json!({"type": "url", "url": "https://example.invalid/b.png"})),
    ])];
    let before = converse_drop_count("image_source_unrepresentable");

    // Act
    build_messages(TEST_ID, &messages).expect("unrepresentable sources must not fail");
    let after = converse_drop_count("image_source_unrepresentable");

    // Assert
    assert_eq!(
        after - before,
        1,
        "two dropped images in one request is one drop event, not two"
    );
}

/// A structurally complete image whose media_type is outside AWS's format
/// table drops on representability, distinctly from the source-shape class.
#[test]
fn unmapped_image_media_type_bumps_the_drop_counter_once() {
    // Arrange
    let messages = vec![user_turn(vec![
        text_part("anchor-image-media"),
        image_part(json!({
            "type": "base64",
            "media_type": "image/tiff",
            "data": "SENTINELIMAGEBYTES",
        })),
    ])];

    // Act / Assert
    assert_content_drop(
        "image_media_type_unsupported",
        &messages,
        "dropping image with unmapped media_type on Converse egress",
        "SENTINELIMAGEBYTES",
        "anchor-image-media",
    );
}

/// A non-data-URI `image_url` is a location this JSON wire cannot
/// dereference.
#[test]
fn unrepresentable_image_url_bumps_the_drop_counter_once() {
    // Arrange
    let messages = vec![user_turn(vec![
        text_part("anchor-image-url"),
        image_url_part(json!({"url": "https://example.invalid/sentinel-url.png"})),
    ])];

    // Act / Assert
    assert_content_drop(
        "image_url_unrepresentable",
        &messages,
        "dropping image_url on Converse egress",
        "sentinel-url.png",
        "anchor-image-url",
    );
}

/// An unrecognized document source kind is unrepresentable rather than
/// malformed: the kind may be a vendor shape a later build learns.
#[test]
fn unrepresentable_document_source_bumps_the_drop_counter_once() {
    // Arrange
    let messages = vec![user_turn(vec![
        text_part("anchor-doc-source"),
        document_part(json!({
            "type": "some-future-source-kind",
            "media_type": "application/pdf",
            "data": "SENTINELDOCSOURCE",
        })),
    ])];

    // Act / Assert
    assert_content_drop(
        "document_source_unrepresentable",
        &messages,
        "dropping unsupported document source type on Converse egress",
        "SENTINELDOCSOURCE",
        "anchor-doc-source",
    );
}

/// A document whose media_type is outside AWS's format table drops on
/// representability.
#[test]
fn unmapped_document_media_type_bumps_the_drop_counter_once() {
    // Arrange
    let messages = vec![user_turn(vec![
        text_part("anchor-doc-media"),
        document_part(json!({
            "type": "base64",
            "media_type": "application/x-sentinel-type",
            "data": "SENTINELDOCBYTES",
        })),
    ])];

    // Act / Assert
    assert_content_drop(
        "document_media_type_unsupported",
        &messages,
        "dropping document with unmapped media_type on Converse egress",
        "SENTINELDOCBYTES",
        "anchor-doc-media",
    );
}

/// An OpenAI-shape file part with no inline base64 PDF bytes has no
/// Converse carrier -- the JSON wire cannot hold a raw file block, so
/// passthrough is not available the way it is for `ContentPart::Other`.
#[test]
fn untranslatable_file_part_bumps_the_drop_counter_once() {
    // Arrange -- a file_id-only reference names bytes that live upstream.
    let messages = vec![user_turn(vec![
        text_part("anchor-file"),
        file_part(json!({"file_id": "file-sentinel-reference"})),
    ])];

    // Act / Assert
    assert_content_drop(
        "file_part_unrepresentable",
        &messages,
        "dropping file part on Converse egress",
        "file-sentinel-reference",
        "anchor-file",
    );
}

/// POSITIVE CONTROL for the whole group: a request carrying only
/// representable siblings of every shape above -- a base64 PNG, a base64
/// PDF document, a base64 PDF file part -- advances NO content-drop counter
/// and emits no drop WARN. Without this, every assertion above could pass
/// against an implementation that counted unconditionally.
#[test]
fn representable_content_parts_advance_no_content_drop_counter() {
    // Arrange
    let classes = [
        "image_source_unrepresentable",
        "image_media_type_unsupported",
        "image_url_unrepresentable",
        "document_source_unrepresentable",
        "document_media_type_unsupported",
        "file_part_unrepresentable",
    ];
    let before: Vec<u64> = classes.iter().map(|c| converse_drop_count(c)).collect();
    let messages = vec![user_turn(vec![
        text_part("survivor"),
        image_part(json!({
            "type": "base64",
            "media_type": "image/png",
            "data": "AAAA",
        })),
        image_url_part(json!({"url": "data:image/png;base64,BBBB"})),
        document_part(json!({
            "type": "base64",
            "media_type": "application/pdf",
            "data": "SURVIVINGDOC",
        })),
        file_part(json!({
            "filename": "notes.pdf",
            "file_data": "data:application/pdf;base64,SURVIVINGFILE",
        })),
    ])];

    // Act
    let mut wire = Value::Null;
    let events = capture_events(|| {
        wire = emitted_wire_value(&messages);
    });
    let after: Vec<u64> = classes.iter().map(|c| converse_drop_count(c)).collect();

    // Assert -- every representable payload reached the wire.
    for payload in ["SURVIVINGDOC", "SURVIVINGFILE"] {
        assert!(
            wire_contains(&wire, payload),
            "`{payload}` is representable and must reach the upstream; emitted body: {wire}"
        );
    }
    assert!(
        wire_texts(&wire).iter().any(|t| t == "survivor"),
        "the anchor text must survive; emitted body: {wire}"
    );
    assert!(
        !events
            .iter()
            .any(|e| e.level == tracing::Level::WARN && e.message.contains("dropping")),
        "nothing was unrepresentable, so no drop WARN is owed; got: {events:?}"
    );
    assert_eq!(
        after, before,
        "a request with nothing dropped must advance no content-drop counter"
    );
}

// ---------------------------------------------------------------------------
// tool_result_media_unrepresentable -- inline media a tool result carries
// that no Converse toolResult variant can type
// ---------------------------------------------------------------------------

fn tool_result_png_block(media_type: &str, b64: &str) -> Value {
    json!({"type": "image", "source": {"type": "base64", "media_type": media_type, "data": b64}})
}

/// Every shape of untypeable media, through both tool-result carriers: the
/// raw Anthropic-shape array, a bare object, and the canonical tool turn.
/// Each row drops the bytes, leaves the placeholder beside the sibling text,
/// warns without the payload, and counts once.
#[test]
fn tool_result_media_the_wire_cannot_type_drops_with_a_placeholder_and_one_count() {
    let b64 = crate::tool_result_blocks::fixture::png_base64();
    let rows: Vec<(&str, Message)> = vec![
        (
            "raw array, unmapped image media type",
            raw_tool_result_turn(json!([
                {"type": "text", "text": "anchor"},
                tool_result_png_block("image/heic", &b64),
            ])),
        ),
        (
            "raw array, media nested in an unmodeled block",
            raw_tool_result_turn(json!([
                {"type": "text", "text": "anchor"},
                {"type": "search_result", "content": [tool_result_png_block("image/png", &b64)]},
            ])),
        ),
        (
            "raw bare object, unmapped document media type",
            raw_tool_result_turn(json!({
                "type": "document",
                "source": {"type": "base64", "media_type": "application/vnd.sqlite3", "data": b64},
            })),
        ),
        (
            "tool turn, image_url data uri with an unmapped media type",
            tool_turn(vec![
                text_part("anchor"),
                image_url_part(json!({"url": format!("data:image/heic;base64,{b64}")})),
            ]),
        ),
        (
            "tool turn, unmapped image media type",
            tool_turn(vec![
                text_part("anchor"),
                image_part(json!({"type": "base64", "media_type": "image/heic", "data": b64})),
            ]),
        ),
    ];
    for (name, message) in rows {
        // Arrange
        let messages = vec![message];
        let before = converse_drop_count("tool_result_media_unrepresentable");

        // Act
        let mut wire = Value::Null;
        let events = capture_events(|| wire = emitted_wire_value(&messages));
        let after = converse_drop_count("tool_result_media_unrepresentable");

        // Assert
        assert!(
            !wire_contains(&wire, &b64),
            "{name}: bytes reached the wire: {wire}"
        );
        assert!(
            wire_texts(&wire)
                .iter()
                .any(|t| t == crate::tool_result_blocks::MEDIA_OMITTED_PLACEHOLDER),
            "{name}: placeholder missing: {wire}"
        );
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

/// POSITIVE CONTROL: the canonical tool turn's `image_url` data URI with a
/// mapped media type, and a bare image object on the raw carrier, ship as
/// the typed toolResult image with the bytes in `source.bytes` only.
#[test]
fn tool_result_image_shapes_ship_as_the_typed_image_variant() {
    let b64 = crate::tool_result_blocks::fixture::png_base64();
    let rows = [
        (
            "tool turn image_url data uri",
            tool_turn(vec![image_url_part(
                json!({"url": format!("data:image/png;base64,{b64}")}),
            )]),
        ),
        (
            "raw bare image object",
            raw_tool_result_turn(tool_result_png_block("image/png", &b64)),
        ),
    ];
    for (name, message) in rows {
        // Arrange
        let messages = vec![message];
        let before = converse_drop_count("tool_result_media_unrepresentable");

        // Act
        let wire = emitted_wire_value(&messages);
        let after = converse_drop_count("tool_result_media_unrepresentable");

        // Assert
        let holders = crate::tool_result_blocks::fixture::strings_holding(&wire, &b64);
        assert_eq!(holders.len(), 1, "{name}: {wire}");
        assert_eq!(holders[0].0, "bytes", "{name}");
        let image = &wire[0]["content"][0]["toolResult"]["content"][0]["image"];
        assert_eq!(image["format"], "png", "{name}: {wire}");
        assert_eq!(after - before, 0, "{name}");
    }
}

/// A tool result value with no inline bytes keeps its JSON fallback: the
/// drop is for media only.
#[test]
fn tool_result_json_without_media_is_kept_and_not_counted() {
    // Arrange
    let messages = vec![raw_tool_result_turn(json!([
        {"type": "search_result", "title": "kept-search", "content": [{"type": "text", "text": "x"}]},
    ]))];
    let before = converse_drop_count("tool_result_media_unrepresentable");

    // Act
    let wire = emitted_wire_value(&messages);
    let after = converse_drop_count("tool_result_media_unrepresentable");

    // Assert
    assert_eq!(
        wire[0]["content"][0]["toolResult"]["content"][0]["json"]["title"],
        "kept-search"
    );
    assert_eq!(after - before, 0);
}

/// A whole-string tool result is the text the tool wrote: it ships as a text
/// block even when it is a data URI, and nothing is counted. An unmodeled
/// block whose `inlineData` / `inline_data` holds no bytes keeps its JSON
/// fallback. An uppercase base64 marker is still media.
#[test]
fn string_results_and_byte_free_inline_data_stay_while_an_uppercase_marker_drops() {
    let b64 = crate::tool_result_blocks::fixture::png_base64();
    let uri = format!("data:image/png;base64,{b64}");
    let byte_free = json!({"type": "search_result", "inlineData": null, "inline_data": {}});
    let rows: Vec<(&str, Value, Value, u64)> = vec![
        ("whole string data uri", json!(uri), json!({"text": uri}), 0),
        (
            "unmodeled block with null and empty inline data",
            json!([byte_free]),
            json!({"json": byte_free}),
            0,
        ),
        (
            "uppercase scheme and base64 marker",
            json!([{"type": "future_media", "payload": format!("DATA:image/png;BASE64,{b64}")}]),
            json!({"text": crate::tool_result_blocks::MEDIA_OMITTED_PLACEHOLDER}),
            1,
        ),
        (
            "data uri string element",
            json!([uri]),
            json!({"text": crate::tool_result_blocks::MEDIA_OMITTED_PLACEHOLDER}),
            1,
        ),
    ];
    for (name, content, expected, expected_delta) in rows {
        // Arrange
        let messages = vec![raw_tool_result_turn(content)];
        let before = converse_drop_count("tool_result_media_unrepresentable");

        // Act
        let wire = emitted_wire_value(&messages);
        let after = converse_drop_count("tool_result_media_unrepresentable");

        // Assert
        assert_eq!(
            wire[0]["content"][0]["toolResult"]["content"][0], expected,
            "{name}: {wire}"
        );
        assert_eq!(after - before, expected_delta, "{name}");
    }
}
