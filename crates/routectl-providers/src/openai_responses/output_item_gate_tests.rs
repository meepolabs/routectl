//! The non-stream provenance gate on upstream output items this lane does not
//! model: a Responses client keeps each one, every other client loses it, and
//! the loss counts once per client request on the census and on the request's
//! observation slot.
//!
//! The unit-test registry is per thread and `complete()` runs on the test's
//! own current-thread runtime, so each delta is exactly what that test caused.

use crate::openai_responses::scratch_jar_test_support::provider_with_scratch_jar;
use std::sync::Arc;

use routectl_core::{
    ChatRequest, ChatResponse, ContentPart, Message, MessageContent, Provider, RequestObservation,
    RequestProvenance, Role, StaticToken, TokenSource,
};
use serde_json::{Value, json};
use tracing_test::traced_test;
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::{AuthKind, LANE, OpenAiResponsesConfig, OpenAiResponsesProvider};
use crate::translation_drop_metrics::{translation_drop_snapshot, translation_lane_seen};

const CLASS: &str = "output_item_unrepresentable";
const UNMODELED: &str = "custom_tool_call";
const ITEM_BODY_SENTINEL: &str = "item-body-sentinel-7f3a";

fn provider(base_url: &str) -> OpenAiResponsesProvider {
    provider_with_scratch_jar(OpenAiResponsesConfig {
        id: "responses-gate".into(),
        auth: Arc::new(StaticToken::new("test-jwt")) as Arc<dyn TokenSource>,
        account_id: Some("acct".into()),
        base_url: base_url.to_string(),
        auth_kind: AuthKind::ApiKey,
        header_extras: Vec::new(),
        user_agent: None,
        session_id: None,
        installation_id: None,
        client_identity: false,
        persist_cookie_jar: true,
        #[cfg(feature = "bedrock")]
        mantle: None,
    })
}

fn request(provenance: RequestProvenance, observation: &RequestObservation) -> ChatRequest {
    let mut req = ChatRequest {
        model: "gpt-test".into(),
        messages: vec![Message {
            refusal: None,
            role: Role::User,
            content: MessageContent::Text("hi".into()),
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
    req.routectl_internal.provenance = provenance;
    req.routectl_internal.observation = Some(observation.clone());
    req
}

fn unmodeled_item(call_id: &str) -> Value {
    json!({"type": UNMODELED, "id": format!("ctc_{call_id}"), "call_id": call_id,
           "name": "exec", "input": ITEM_BODY_SENTINEL, "status": "completed"})
}

fn message_item(content: Value) -> Value {
    json!({"type": "message", "id": "m1", "role": "assistant", "status": "completed",
           "content": content})
}

/// An upstream answer whose output holds `items`, as the one SSE terminal
/// event `complete()` drains.
fn upstream(items: Vec<Value>) -> ResponseTemplate {
    let body = json!({"id": "resp_1", "object": "response", "created_at": 1_700_000_000_i64,
                      "status": "completed", "model": "gpt-test", "output": items,
                      "usage": {"input_tokens": 3, "output_tokens": 1, "total_tokens": 4}});
    let event = json!({"type": "response.completed", "response": body});
    ResponseTemplate::new(200)
        .insert_header("content-type", "text/event-stream")
        .set_body_string(format!("data: {event}\n\n"))
}

fn text_with_unmodeled_items(count: usize) -> Vec<Value> {
    let mut items = vec![message_item(
        json!([{"type": "output_text", "text": "ok", "annotations": []}]),
    )];
    items.extend((0..count).map(|n| unmodeled_item(&format!("call_{n}"))));
    items
}

async fn complete_against(template: ResponseTemplate, req: ChatRequest) -> ChatResponse {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(template)
        .mount(&server)
        .await;
    provider(&server.uri())
        .complete(req)
        .await
        .expect("complete")
}

fn census() -> u64 {
    translation_drop_snapshot()
        .into_iter()
        .find(|e| e.lane == LANE && e.drop_class == CLASS)
        .map_or(0, |e| e.drop_count)
}

fn type_tags(resp: &ChatResponse) -> Vec<String> {
    match &resp.choices[0].message.content {
        MessageContent::Parts(parts) => parts
            .iter()
            .filter_map(|p| match p {
                ContentPart::Other { type_tag, .. } => Some(type_tag.clone()),
                ContentPart::Known(_) => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

#[tokio::test]
async fn a_non_responses_client_loses_the_unmodeled_item_and_counts_it_once() {
    // (row, provenance, unmodeled items upstream, item kept, drops counted)
    let rows = [
        (
            "anthropic client",
            RequestProvenance::AnthropicIngress,
            1,
            false,
            1,
        ),
        ("chat client", RequestProvenance::OpenaiIngress, 1, false, 1),
        ("library caller", RequestProvenance::Library, 1, false, 1),
        (
            "two items, one request",
            RequestProvenance::OpenaiIngress,
            2,
            false,
            1,
        ),
        (
            "responses client",
            RequestProvenance::ResponsesIngress,
            1,
            true,
            0,
        ),
    ];
    for (row, provenance, items, kept, drops) in rows {
        // Arrange
        let slot = RequestObservation::new();
        let (census_before, seen_before) = (census(), translation_lane_seen(LANE));

        // Act
        let resp = complete_against(
            upstream(text_with_unmodeled_items(items)),
            request(provenance, &slot),
        )
        .await;

        // Assert
        let tags = type_tags(&resp);
        if kept {
            assert_eq!(tags, vec![UNMODELED.to_string()], "{row}");
        } else {
            assert!(tags.is_empty(), "{row}: {tags:?}");
            assert!(
                matches!(&resp.choices[0].message.content, MessageContent::Text(t) if t == "ok"),
                "{row}: the surviving text keeps the text-only shape, got {:?}",
                resp.choices[0].message.content
            );
        }
        assert_eq!(census() - census_before, drops, "{row}: census");
        assert_eq!(
            slot.snapshot().translation_drops,
            drops,
            "{row}: observation"
        );
        assert_eq!(
            translation_lane_seen(LANE) - seen_before,
            1,
            "{row}: the request reached the lane"
        );
        assert_eq!(
            resp.choices[0].finish_reason.as_deref(),
            Some("stop"),
            "{row}: finish reason"
        );
    }
}

#[tokio::test]
async fn a_retried_request_counts_the_dropped_item_once() {
    // Arrange: one client request normalized twice (a retry on one target).
    let slot = RequestObservation::new();
    let before = census();

    // Act
    for _ in 0..2 {
        complete_against(
            upstream(text_with_unmodeled_items(1)),
            request(RequestProvenance::AnthropicIngress, &slot),
        )
        .await;
    }

    // Assert
    assert_eq!(census() - before, 1);
    assert_eq!(slot.snapshot().translation_drops, 1);
}

/// For any client but a Responses one, a whole reply's refusal text is on
/// `message.refusal` alone: no content part repeats it, and what is left of
/// the content is plain text, or null when nothing is left. An empty refusal
/// is not one. A Responses client keeps the parts in place. Moving a refusal
/// is no loss, so only an unmodeled item counts.
#[tokio::test]
async fn refusal_text_moves_to_the_message_for_every_other_client() {
    let no = |text: &str| json!({"type": "refusal", "refusal": text});
    let yes = |text: &str| json!({"type": "output_text", "text": text, "annotations": []});
    let kept = |text: &str| json!({"type": "text", "text": text});
    let call = json!({"type": "function_call", "id": "fc_1", "call_id": "c1", "name": "look",
                      "arguments": "{}", "status": "completed"});
    let tool_use = json!({"type": "tool_use", "id": "c1", "name": "look", "input": {}});
    // (row, upstream items, refusal, content elsewhere, content for a
    // Responses client, unmodeled items lost elsewhere)
    let rows = [
        (
            "alone",
            vec![message_item(json!([no("no")]))],
            Some("no"),
            json!(null),
            json!([no("no")]),
            0,
        ),
        (
            "between texts",
            vec![message_item(json!([yes("a"), no("no"), yes("b")]))],
            Some("no"),
            json!("ab"),
            json!([kept("a"), no("no"), kept("b")]),
            0,
        ),
        (
            "in two items",
            vec![
                message_item(json!([no("no ")])),
                message_item(json!([no("way")])),
            ],
            Some("no way"),
            json!(null),
            json!([no("no "), no("way")]),
            0,
        ),
        (
            "before a call",
            vec![message_item(json!([yes("a"), no("no")])), call],
            Some("no"),
            json!([kept("a"), tool_use]),
            json!([kept("a"), no("no"), tool_use]),
            0,
        ),
        (
            "beside an unmodeled item",
            vec![message_item(json!([no("no")])), json!({"type": UNMODELED})],
            Some("no"),
            json!(null),
            json!([no("no"), {"type": UNMODELED}]),
            1,
        ),
        (
            "empty",
            vec![message_item(json!([no("")]))],
            None,
            json!(null),
            json!([no("")]),
            0,
        ),
        (
            "empty, after text",
            vec![message_item(json!([yes("a"), no("")]))],
            None,
            json!("a"),
            json!([kept("a"), no("")]),
            0,
        ),
        (
            "text alone (control)",
            vec![message_item(json!([yes("a")]))],
            None,
            json!("a"),
            json!("a"),
            0,
        ),
    ];
    for (row, items, refusal, elsewhere, to_responses, lost) in rows {
        for provenance in [
            RequestProvenance::OpenaiIngress,
            RequestProvenance::AnthropicIngress,
            RequestProvenance::Library,
            RequestProvenance::ResponsesIngress,
        ] {
            // Arrange
            let slot = RequestObservation::new();
            let is_responses = provenance == RequestProvenance::ResponsesIngress;

            // Act
            let resp = complete_against(upstream(items.clone()), request(provenance, &slot)).await;

            // Assert
            let name = format!("{row}, {provenance:?}");
            let message = &resp.choices[0].message;
            let content = serde_json::to_value(&message.content).expect("content");
            let (refusal, expected, lost) = if is_responses {
                (None, &to_responses, 0)
            } else {
                (refusal, &elsewhere, lost)
            };
            assert_eq!(message.refusal.as_deref(), refusal, "{name}");
            assert_eq!(content, *expected, "{name}");
            assert_eq!(slot.snapshot().translation_drops, lost, "{name}: drops");
        }
    }
}

#[traced_test]
#[tokio::test]
async fn the_drop_log_names_the_item_type_and_never_its_body() {
    // Arrange
    let slot = RequestObservation::new();

    // Act
    complete_against(
        upstream(text_with_unmodeled_items(1)),
        request(RequestProvenance::AnthropicIngress, &slot),
    )
    .await;

    // Assert
    assert!(logs_contain("dropping unmodeled output items"));
    assert!(logs_contain(UNMODELED));
    assert!(!logs_contain(ITEM_BODY_SENTINEL));
}

#[tokio::test]
async fn usage_members_stay_only_for_a_responses_client() {
    // (row, provenance, members kept)
    let rows = [
        (
            "anthropic client",
            RequestProvenance::AnthropicIngress,
            false,
        ),
        ("chat client", RequestProvenance::OpenaiIngress, false),
        ("library caller", RequestProvenance::Library, false),
        (
            "responses client",
            RequestProvenance::ResponsesIngress,
            true,
        ),
    ];
    for (row, provenance, kept) in rows {
        // Arrange
        let slot = RequestObservation::new();
        let body = json!({"id": "resp_1", "object": "response", "created_at": 1_700_000_000_i64,
                          "status": "completed", "model": "gpt-test", "output": [],
                          "usage": {"input_tokens": 3, "output_tokens": 1, "total_tokens": 4,
                                    "output_tokens_details": {"reasoning_tokens": 1, "x": 2}}});
        let event = json!({"type": "response.completed", "response": body});
        let template = ResponseTemplate::new(200)
            .insert_header("content-type", "text/event-stream")
            .set_body_string(format!("data: {event}\n\n"));

        // Act
        let resp = complete_against(template, request(provenance, &slot)).await;

        // Assert
        let usage = resp.usage.expect("usage");
        assert_eq!(usage.reasoning_tokens, Some(1), "{row}: typed read kept");
        assert_eq!(!usage.extras.is_empty(), kept, "{row}: {:?}", usage.extras);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn the_drop_log_scrubs_credential_shaped_item_types() {
    use crate::upstream_log::tests::{assert_tag_scrubbed, planted_tags};
    for (row, tag, expected, planted) in planted_tags() {
        let slot = RequestObservation::new();
        let mut items = text_with_unmodeled_items(0);
        items.push(json!({"type": tag, "id": "x1", "status": "completed"}));

        let (_, events) = routectl_testkit::with_capture(complete_against(
            upstream(items),
            request(RequestProvenance::AnthropicIngress, &slot),
        ))
        .await;

        assert_tag_scrubbed(
            row,
            &events,
            (tracing::Level::WARN, "dropping unmodeled output items"),
            "item_types",
            &expected,
            planted,
        );
    }
}
