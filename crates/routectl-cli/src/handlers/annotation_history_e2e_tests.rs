//! What each provider format sends upstream for a Responses client's history
//! whose answers name their sources in `annotations`. Each case runs the real
//! ingress, router and provider against a loopback stub.

use axum::http::StatusCode;
use routectl_providers::openai_responses::AuthKind;
use serde_json::{Value, json};

use super::past_freeform_call_e2e_tests::{Answer, Client, Gateway, Target};

const TARGETS: [Target; 8] = [
    Target::Responses(AuthKind::ApiKey),
    Target::Responses(AuthKind::ChatgptOauth),
    Target::Responses(AuthKind::BedrockMantle),
    Target::Compat,
    Target::Anthropic,
    Target::Converse,
    Target::Invoke,
    Target::Gemini,
];

fn history(annotations: &Value) -> Value {
    json!({"model": "a", "stream": false, "store": false, "input": [
        {"type": "message", "role": "user",
         "content": [{"type": "input_text", "text": "go"}]},
        {"type": "message", "id": "msg_1", "role": "assistant", "status": "completed",
         "content": [{"type": "output_text", "text": "caf\u{e9} [1]",
                      "annotations": annotations}]},
        {"type": "message", "role": "user",
         "content": [{"type": "input_text", "text": "next"}]},
    ]})
}

/// OpenAI's own surfaces get the list as the client wrote it. Every other
/// upstream gets what it gets for an answer with no sources.
#[tokio::test]
async fn sources_in_a_history_reach_openai_as_written_and_change_no_other_request() {
    let sources = json!([{"type": "url_citation", "url": "https://example.com/a", "title": "A",
                          "start_index": 5, "end_index": 8}]);
    for target in TARGETS {
        // Arrange
        let mut sent = Vec::new();
        for annotations in [&json!([]), &sources] {
            let gateway = Gateway::new(&[(target, Answer::Serves)], false).await;

            // Act
            let reply = gateway.send(Client::Responses, &history(annotations)).await;

            // Assert
            assert_eq!(reply.status, StatusCode::OK, "{target:?}: {}", reply.body);
            sent.push(gateway.received_text().await);
        }
        let [without, with] = &sent[..] else {
            panic!("two requests")
        };
        let forwards = matches!(
            target,
            Target::Responses(AuthKind::ApiKey | AuthKind::ChatgptOauth)
        );
        let expected = if forwards {
            let empty = r#""annotations":[]"#;
            assert_eq!(without.matches(empty).count(), 1, "{target:?}: {without}");
            without.replace(empty, &format!(r#""annotations":{sources}"#))
        } else {
            without.clone()
        };
        assert_eq!(*with, expected, "{target:?}");
    }
}
