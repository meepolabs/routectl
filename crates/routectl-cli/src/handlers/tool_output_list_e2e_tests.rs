//! A tool result a Responses client sends as a list of items: what each
//! provider class receives. Every case runs through the real
//! `ingress_handle` with every request wire-checked, to the body a loopback
//! mock got.

use routectl_router::ProviderEntry;
use serde_json::{Value, json};

use super::chat_search_e2e_tests::gemini_complete;
use super::zero_detection_tests::{
    ALIAS, BEDROCK_MODEL_ID, BedrockShape, Case, Egress, Ingress, anthropic_complete,
    anthropic_provider, case, chat_complete, chat_provider, converse_complete, responses_provider,
    responses_stream, serve_recording, undeclared,
};

const FIRST_PARTY_LANES: [(&str, Egress); 2] = [
    ("api key", Egress::Entry(responses_provider)),
    ("chatgpt-oauth", Egress::ResponsesChatgptOauth),
];

const RESPONSES_LANES: [(&str, Egress); 3] = [
    FIRST_PARTY_LANES[0],
    FIRST_PARTY_LANES[1],
    ("bedrock mantle", Egress::ResponsesMantle),
];

fn text(text: &str) -> Value {
    json!({"type": "input_text", "text": text})
}

/// The item Codex CLI 0.180.0 opens every MCP tool result with.
fn wall_time() -> Value {
    text("Wall time: 0.0022 seconds\nOutput:")
}

fn image() -> Value {
    json!({"type": "input_image", "image_url": "data:image/png;base64,iVBORw0KGgo="})
}

/// A user turn and one call, answered by an item of `kind` holding `output`.
fn answered_call(kind: &str, output: &Value) -> Vec<Value> {
    let call = match kind {
        "custom_tool_call_output" => {
            json!({"type": "custom_tool_call", "call_id": "c1", "name": "f", "input": "x"})
        }
        _ => json!({"type": "function_call", "call_id": "c1", "name": "f", "arguments": "{}"}),
    };
    vec![
        json!({"type": "message", "role": "user", "content": [text("add 17 and 25")]}),
        call,
        json!({"type": kind, "call_id": "c1", "output": output}),
    ]
}

fn responses_case(egress: Egress, input: &[Value]) -> Case {
    let mut probe = case(
        "tool output list",
        Ingress::Responses,
        json!({"model": ALIAS, "stream": true, "input": input}),
        responses_stream(),
        responses_provider,
    );
    probe.egress = egress;
    probe
}

async fn sent(case: &Case) -> Value {
    let (_router, _client, upstream) = serve_recording(case).await;
    assert_eq!(upstream.len(), 1, "one request reaches the provider");
    serde_json::from_slice(&upstream[0]).expect("upstream body is JSON")
}

#[tokio::test]
async fn a_responses_provider_receives_a_tool_output_as_the_client_sent_it() {
    let rows = [
        ("an mcp result", json!([wall_time(), text("42")])),
        (
            "several texts",
            json!([wall_time(), text("one"), text("caf\u{e9}\n")]),
        ),
        ("one text", json!([wall_time()])),
        ("one empty text", json!([text("")])),
        (
            "an empty text between two",
            json!([text("a"), text(""), text("b")]),
        ),
        ("an empty list", json!([])),
        (
            "texts around an image",
            json!([wall_time(), text("one"), image(), text("two")]),
        ),
        ("a string", json!("one\ntwo")),
        ("an empty string", json!("")),
    ];
    let mut mismatches = Vec::new();
    for (lane, egress) in RESPONSES_LANES {
        for (row, output) in &rows {
            let input = answered_call("function_call_output", output);

            let body = sent(&responses_case(egress, &input)).await;
            let findings = undeclared(responses_case(egress, &input)).await;

            if body["input"] != json!(input) {
                mismatches.push(format!("{lane}, {row}: sent {}", body["input"][2]));
            }
            mismatches.extend(findings.iter().map(|f| format!("{lane}, {row}: {f}")));
        }
    }
    assert!(mismatches.is_empty(), "{mismatches:#?}");
}

#[tokio::test]
async fn a_first_party_provider_receives_listed_outputs_with_their_item_id() {
    let output = json!([wall_time(), text("42")]);
    for (lane, egress) in FIRST_PARTY_LANES {
        for kind in ["function_call_output", "custom_tool_call_output"] {
            let mut input = answered_call(kind, &output);
            input[2]["id"] = json!("fco_1");

            let body = sent(&responses_case(egress, &input)).await;
            let findings = undeclared(responses_case(egress, &input)).await;

            assert_eq!(body["input"], json!(input), "{lane}, {kind}");
            assert_eq!(findings, Vec::<String>::new(), "{lane}, {kind}");
        }
    }
}

/// The next turn replays the first turn's items, so what the provider cached
/// must come again byte for byte, with the new items after it.
#[tokio::test]
async fn the_next_turn_repeats_the_bytes_of_a_listed_tool_output() {
    for (lane, egress) in RESPONSES_LANES {
        // Arrange
        let output = json!([wall_time(), text("42")]);
        let first = answered_call("function_call_output", &output);
        let mut second = first.clone();
        second.extend([
            json!({"type": "message", "role": "assistant",
                   "content": [{"type": "output_text", "text": "42"}]}),
            json!({"type": "message", "role": "user", "content": [text("again")]}),
        ]);

        // Act
        let before = sent(&responses_case(egress, &first)).await;
        let after = sent(&responses_case(egress, &second)).await;

        // Assert
        let items = |body: &Value| -> Vec<String> {
            let input = body["input"].as_array().expect("input array");
            input.iter().map(Value::to_string).collect()
        };
        let (before, after) = (items(&before), items(&after));
        assert_eq!(after.len(), second.len(), "{lane}");
        assert_eq!(after[..before.len()], before, "{lane}");
        assert!(
            before[2].contains(&output.to_string()),
            "{lane}: {before:?}"
        );
    }
}

#[tokio::test]
async fn a_text_list_from_a_client_of_another_format_is_still_sent_as_one_string() {
    let blocks = json!([{"type": "text", "text": "one"}, {"type": "text", "text": "two"}]);
    let chat = json!({"model": ALIAS, "messages": [
        {"role": "user", "content": "go"},
        {"role": "assistant", "content": null, "tool_calls": [
            {"id": "c1", "type": "function", "function": {"name": "f", "arguments": "{}"}}]},
        {"role": "tool", "tool_call_id": "c1", "content": blocks}]});
    let messages = json!({"model": ALIAS, "max_tokens": 16, "messages": [
        {"role": "user", "content": "go"},
        {"role": "assistant", "content": [
            {"type": "tool_use", "id": "c1", "name": "f", "input": {}}]},
        {"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "c1", "content": blocks}]}]});
    for (lane, egress) in RESPONSES_LANES {
        for (ingress, body) in [(Ingress::Chat, &chat), (Ingress::Anthropic, &messages)] {
            let mut probe = responses_case(egress, &[]);
            probe.ingress = ingress;
            probe.body = body.clone();

            let body = sent(&probe).await;

            assert_eq!(
                body["input"][2],
                json!({"type": "function_call_output", "call_id": "c1", "output": "one\ntwo"}),
                "{lane}, {ingress:?}"
            );
        }
    }
}

/// A list of one text means the same as the text to a provider of another
/// format, which receives one body for both.
#[tokio::test]
async fn a_provider_of_another_format_receives_a_one_text_list_as_the_text() {
    fn gemini_provider(base: &str) -> ProviderEntry {
        ProviderEntry::gemini(crate::test_secret::file_ref("k")).with_base_url(base)
    }
    let lanes = [
        (
            "anthropic-api",
            Egress::Entry(anthropic_provider),
            anthropic_complete(),
        ),
        (
            "openai-compat",
            Egress::Entry(chat_provider),
            chat_complete(),
        ),
        ("gemini", Egress::Entry(gemini_provider), gemini_complete()),
        (
            "bedrock converse",
            Egress::Bedrock {
                shape: BedrockShape::Converse,
                model_id: BEDROCK_MODEL_ID,
            },
            converse_complete(),
        ),
    ];
    for (lane, egress, upstream) in lanes {
        let mut bodies = Vec::new();
        for output in [json!([text("42 degrees")]), json!("42 degrees")] {
            let input = answered_call("function_call_output", &output);
            let mut probe = responses_case(egress, &input);
            probe.body["stream"] = json!(false);
            probe.upstream = upstream.clone();
            bodies.push(sent(&probe).await);
        }

        assert!(bodies[0].to_string().contains("42 degrees"), "{lane}");
        assert_eq!(bodies[0], bodies[1], "{lane}");
    }
}
