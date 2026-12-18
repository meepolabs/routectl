//! Translation telemetry of the Invoke lane: the request-volume denominator,
//! and the unrecognized `response_format` drop counted under this lane rather
//! than the anthropic lane whose assembly builds the body.

use serde_json::json;

use routectl_core::{ChatRequest, Message, MessageContent, Role};

use super::{LANE, normalize_request};
use crate::anthropic_api::request_drop_counter_tests::{
    client_native_format_with_name_and_strict, json_schema_response_format,
    schema_past_the_repair_depth_bound,
};
use crate::bedrock::{BedrockApiShape, BedrockConfig, BedrockCreds};

const DROP_CLASS: &str = "response_format_unrepresentable";

fn cfg() -> BedrockConfig {
    BedrockConfig {
        id: "bedrock:test".into(),
        region: "us-west-2".into(),
        model_id: "anthropic.claude-haiku-4-5".into(),
        api_shape: BedrockApiShape::Invoke,
        creds: BedrockCreds::BearerKey { key: "test".into() },
        user_agent: None,
        header_extras: Vec::new(),
    }
}

fn user_req() -> ChatRequest {
    ChatRequest {
        model: "anthropic.claude-haiku-4-5".into(),
        messages: vec![Message {
            refusal: None,
            role: Role::User,
            content: MessageContent::Text("hello".into()),
            reasoning: None,
            reasoning_details: vec![],
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extras: serde_json::Map::new(),
        }]
        .into(),
        max_tokens: Some(64),
        ..Default::default()
    }
}

fn drop_count(lane: &str) -> u64 {
    class_count(lane, DROP_CLASS)
}

fn class_count(lane: &str, class: &str) -> u64 {
    crate::translation_drop_metrics::translation_drop_snapshot()
        .into_iter()
        .find(|e| e.lane == lane && e.drop_class == class)
        .map_or(0, |e| e.drop_count)
}

const FORMAT_KEYS_CLASS: &str = "response_format_keys_unrepresentable";

/// Every Invoke request counts toward this lane's denominator exactly once,
/// including one that fails assembly.
#[test]
fn every_invoke_request_counts_toward_the_lane_denominator() {
    // Arrange: one clean request and one the replay invariant rejects.
    let clean = user_req();
    let mut rejected = user_req();
    rejected.messages = vec![Message {
        refusal: None,
        role: Role::Tool,
        content: MessageContent::Text("result".into()),
        reasoning: None,
        reasoning_details: vec![],
        name: None,
        tool_call_id: None,
        tool_calls: None,
        extras: serde_json::Map::new(),
    }]
    .into();

    // Act
    let before = crate::translation_drop_metrics::translation_lane_seen(LANE);
    let _ = normalize_request(&cfg(), &clean).expect("the clean request assembles");
    let _ = normalize_request(&cfg(), &rejected).expect_err("the malformed request is rejected");
    let after = crate::translation_drop_metrics::translation_lane_seen(LANE);

    // Assert
    assert_eq!(after - before, 2, "one count per request, failed or not");
}

/// SINGLE-SOURCE pin for this lane: the directive is absent from the body
/// that ships, counted once here, and credited to no other lane.
#[test]
fn an_unrecognized_response_format_is_absent_from_the_invoke_body_and_counted() {
    // Arrange
    let mut req = user_req();
    req.response_format = Some(json!({"type": "zz_grammar_mode"}));

    // Act
    let (invoke_before, anthropic_before) = (drop_count(LANE), drop_count("anthropic"));
    let body = normalize_request(&cfg(), &req).expect("invoke body assembles");
    let (invoke_after, anthropic_after) = (drop_count(LANE), drop_count("anthropic"));

    // Assert
    let rendered = serde_json::to_string(&body).expect("body serializes");
    assert!(!rendered.contains("zz_grammar_mode"), "{rendered}");
    assert!(body.get("output_config").is_none(), "{rendered}");
    assert_eq!(invoke_after - invoke_before, 1);
    assert_eq!(
        anthropic_after, anthropic_before,
        "an Invoke request is not anthropic traffic"
    );
}

/// The flush runs on the Err arm of the shared assembly too: the directive is
/// dropped by the converter, then the schema repair rejects the request.
#[test]
fn an_unrecognized_response_format_still_counts_when_invoke_assembly_fails() {
    // Arrange
    let mut req = user_req();
    req.response_format = Some(json!({"type": "zz_grammar_mode"}));
    req.provider_extras = Some(schema_past_the_repair_depth_bound());

    // Act
    let before = drop_count(LANE);
    let outcome = normalize_request(&cfg(), &req);
    let after = drop_count(LANE);

    // Assert
    assert!(outcome.is_err(), "the fixture must fail assembly");
    assert_eq!(after - before, 1);
}

/// POSITIVE CONTROL: a mapped directive leaves the counter untouched.
#[test]
fn a_mapped_response_format_counts_no_invoke_drop() {
    // Arrange
    let mut req = user_req();
    req.response_format = Some(json!({"type": "json_object"}));

    // Act
    let before = drop_count(LANE);
    let body = normalize_request(&cfg(), &req).expect("invoke body assembles");
    let after = drop_count(LANE);

    // Assert
    assert_eq!(body["output_config"]["format"]["type"], "json_object");
    assert_eq!(after, before);
}

/// SINGLE-SOURCE pin for this lane's `name` / `strict` conversion loss: the
/// converted format ships without them, counted once here and credited to no
/// other lane.
#[test]
fn response_format_name_and_strict_count_once_on_the_invoke_lane() {
    // Arrange
    let mut req = user_req();
    req.response_format = Some(json_schema_response_format(
        json!({"name": "widget", "strict": true}),
    ));

    // Act
    let before = (
        class_count(LANE, FORMAT_KEYS_CLASS),
        class_count("anthropic", FORMAT_KEYS_CLASS),
    );
    let body = normalize_request(&cfg(), &req).expect("invoke body assembles");
    let after = (
        class_count(LANE, FORMAT_KEYS_CLASS),
        class_count("anthropic", FORMAT_KEYS_CLASS),
    );

    // Assert
    let format = &body["output_config"]["format"];
    assert_eq!(format["type"], "json_schema", "{body}");
    assert!(
        format.get("name").is_none() && format.get("strict").is_none(),
        "{body}"
    );
    assert_eq!(after.0 - before.0, 1);
    assert_eq!(
        after.1, before.1,
        "an Invoke request is not anthropic traffic"
    );
}

/// The flush runs on the Err arm of the shared assembly: the converted format
/// ships, then the schema repair rejects it.
#[test]
fn response_format_name_still_counts_when_invoke_assembly_fails() {
    // Arrange
    let deep = schema_past_the_repair_depth_bound()["output_config"]["format"]["schema"].clone();
    let mut req = user_req();
    req.response_format = Some(json!({
        "type": "json_schema",
        "json_schema": {"name": "widget", "schema": deep}
    }));

    // Act
    let before = class_count(LANE, FORMAT_KEYS_CLASS);
    let outcome = normalize_request(&cfg(), &req);
    let after = class_count(LANE, FORMAT_KEYS_CLASS);

    // Assert
    assert!(outcome.is_err(), "the fixture must fail assembly");
    assert_eq!(after - before, 1);
}

/// A client-native format's scrubbed keys, and a conversion that lost to it,
/// count nothing; the client format is what ships in both rows.
#[test]
fn invoke_response_format_key_loss_counts_nothing_for_a_client_native_format() {
    let mut client_native = user_req();
    client_native.provider_extras = Some(client_native_format_with_name_and_strict());
    let mut lost_to_client = client_native.clone();
    lost_to_client.response_format = Some(json_schema_response_format(
        json!({"name": "converted", "strict": true}),
    ));
    let rows = [
        ("client-native format scrubbed", client_native),
        ("conversion lost to a client-native format", lost_to_client),
    ];
    for (row, req) in rows {
        // Act
        let before = class_count(LANE, FORMAT_KEYS_CLASS);
        let body = normalize_request(&cfg(), &req).expect("invoke body assembles");
        let after = class_count(LANE, FORMAT_KEYS_CLASS);

        // Assert
        let format = &body["output_config"]["format"];
        assert!(
            format["schema"]["properties"]
                .get("client_marker")
                .is_some(),
            "row {row}: the client format must ship: {body}"
        );
        assert!(
            format.get("name").is_none() && format.get("strict").is_none(),
            "row {row}: {body}"
        );
        assert_eq!(after, before, "row {row}");
    }
}

fn system_turn_with_image(text: &str) -> Message {
    Message {
        refusal: None,
        role: Role::System,
        content: MessageContent::Parts(vec![
            routectl_core::ContentPart::Known(routectl_core::KnownContentPart::Text {
                text: text.into(),
                citations: None,
                cache_control: None,
                extras: serde_json::Map::new(),
            }),
            routectl_core::ContentPart::Known(routectl_core::KnownContentPart::ImageUrl {
                image_url: json!({"url": "https://example.com/a.png"}),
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
    }
}

/// With no top-level system, Invoke lifts a leading system turn's text into
/// the `system` field and counts its image lost under this lane, never the
/// anthropic lane whose assembly builds the body. With a top-level system the
/// turn is placed by position: before the user turn it opens that message,
/// image included, so nothing is lost or counted.
#[test]
fn a_non_text_system_part_is_counted_on_the_invoke_lane() {
    let class = "system_part_unrepresentable";
    let rows: [(&str, Option<&str>, u64); 2] = [
        ("lifted with no top-level system", None, 1),
        ("carried beside a top-level system", Some("be brief"), 0),
    ];
    for (name, system, expected) in rows {
        let mut req = user_req();
        req.system = system.map(|s| routectl_core::SystemContent::Text(s.into()));
        let mut messages = req.messages.to_vec();
        messages.insert(0, system_turn_with_image("match this"));
        req.messages = messages.into();

        let before = (class_count(LANE, class), class_count("anthropic", class));
        let body = normalize_request(&cfg(), &req).expect("assembles");
        let after = (class_count(LANE, class), class_count("anthropic", class));

        assert_eq!(after.0 - before.0, expected, "{name}");
        assert_eq!(after.1 - before.1, 0, "{name}");
        if system.is_none() {
            assert_eq!(body["system"], json!("match this"), "{name}: {body}");
            assert!(!body.to_string().contains("example.com"), "{name}: {body}");
        } else {
            assert_eq!(body["system"], json!("be brief"), "{name}: {body}");
            assert_eq!(body["messages"][0]["role"], "user", "{name}: {body}");
            assert_eq!(
                body["messages"][0]["content"][1]["type"], "image",
                "{name}: {body}"
            );
        }
    }
}

/// Three assistant turns of plain reasoning are one drop per request on the
/// Invoke lane, declared at each client index under the client's keys, and
/// absent from the body.
#[test]
fn plain_text_history_reasoning_counts_once_and_is_declared_on_the_invoke_lane() {
    use crate::plaintext_reasoning::test_support as plain;

    // Arrange
    let (req, tap) = plain::tapped(&plain::chat_request_with_plain_reasoning(
        "anthropic.claude-haiku-4-5",
    ));

    // Act
    let before = plain::drop_count(LANE);
    let body = normalize_request(&cfg(), &req).expect("invoke body assembles");
    let after = plain::drop_count(LANE);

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
fn signed_history_reasoning_counts_no_plain_text_drop_on_the_invoke_lane() {
    use crate::plaintext_reasoning::test_support as plain;

    let req = plain::signed_only_request("anthropic.claude-haiku-4-5");

    let body =
        crate::translation_drop_metrics::assert_lane_ran_uncounted(LANE, plain::CLASS, || {
            normalize_request(&cfg(), &req).expect("invoke body assembles")
        });

    assert!(body.to_string().contains("signed part"), "{body}");
}

/// Plain reasoning duplicated by a typed detail counts unless the Invoke
/// body sends the detail: an unsigned one is not sent, a signed one is.
#[test]
fn a_plain_value_duplicated_by_an_unsent_detail_counts_on_the_invoke_lane() {
    use crate::plaintext_reasoning::test_support as plain;

    plain::assert_duplicate_rows(
        LANE,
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
        |req| normalize_request(&cfg(), req).expect("invoke body assembles"),
    );
}

/// The Responses reasoning remainder on the Invoke lane: a requested summary
/// ships as a summarized display beside active thinking, any other control
/// counts once, and the remainder is declared removed on every row.
#[test]
fn responses_reasoning_controls_count_once_and_are_declared_on_the_invoke_lane() {
    use crate::responses_reasoning::test_support as remainder;

    remainder::assert_remainder_rows(LANE, "anthropic.claude-haiku-4-5", |req| {
        let body = normalize_request(&cfg(), req).expect("invoke body assembles");
        assert!(body.get("reasoning").is_none(), "{body}");
        body.get("thinking").cloned().unwrap_or_default()
    });
}

/// Invoke shares the Anthropic assembly: a tool turn's inline file with no
/// document form becomes the placeholder, counted once under this lane and
/// never under the anthropic lane.
#[test]
fn a_tool_turn_inline_file_without_a_document_form_becomes_the_placeholder_on_invoke() {
    use crate::anthropic_api::request_drop_counter_tests::{
        file_content_part, inline_png_file, tool_result_media_drop_count, tool_turn_request,
    };
    // Arrange
    let b64 = crate::tool_result_blocks::fixture::png_base64();
    let req = tool_turn_request(
        "anthropic.claude-haiku-4-5",
        vec![file_content_part(inline_png_file(&b64, "data"))],
    );
    let before = (
        tool_result_media_drop_count(LANE),
        tool_result_media_drop_count("anthropic"),
    );

    // Act
    let body = normalize_request(&cfg(), &req).expect("assembles");
    let after = (
        tool_result_media_drop_count(LANE),
        tool_result_media_drop_count("anthropic"),
    );

    // Assert
    assert!(
        crate::tool_result_blocks::fixture::strings_holding(&body, &b64).is_empty(),
        "bytes reached the wire"
    );
    assert_eq!(
        body["messages"][2]["content"][0]["content"],
        json!([{"type": "text", "text": crate::tool_result_blocks::MEDIA_OMITTED_PLACEHOLDER}]),
        "{body}"
    );
    assert_eq!(after.0 - before.0, 1);
    assert_eq!(after.1 - before.1, 0);
}
