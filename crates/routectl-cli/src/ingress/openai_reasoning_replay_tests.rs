//! A Chat client's prior-turn reasoning, round-tripped through the Chat
//! ingress and the openai-compat egress, leaves no undeclared difference
//! under any message's reasoning members: the wire diff of the client body
//! against the body sent is clean there for every spelling and dialect.

use axum::http::HeaderMap;
use routectl_core::wire_check::{LaneClass, Leg, WireTap, diff};
use routectl_core::{CoreHistoryReasoning, CoreReasoningDialect, Provider};
use routectl_providers::openai_compat::{OpenAiCompatConfig, OpenAiCompatProvider};
use serde_json::{Value, json};

use crate::ingress::IngressAdapter;
use crate::ingress::openai::OpenAiIngress;

const THOUGHT: &str = "I should call lookup";

/// The reasoning members of an assistant turn in each client spelling.
fn spellings() -> [(&'static str, Value); 3] {
    [
        ("reasoning", json!({"reasoning": THOUGHT})),
        ("reasoning_content", json!({"reasoning_content": THOUGHT})),
        (
            "both",
            json!({"reasoning": THOUGHT, "reasoning_content": THOUGHT}),
        ),
    ]
}

fn assistant_tool_turn(reasoning: &Value) -> Value {
    let mut turn = json!({
        "role": "assistant",
        "content": null,
        "tool_calls": [{"id": "call_1", "type": "function",
                        "function": {"name": "lookup", "arguments": "{\"q\":\"x\"}"}}]
    });
    turn.as_object_mut()
        .expect("object")
        .extend(reasoning.as_object().expect("object").clone());
    turn
}

/// A Chat client body: a leading system turn, then a tool conversation
/// whose assistant turn carries reasoning and a tool call.
fn tool_conversation(reasoning: &Value) -> Value {
    json!({
        "model": "m",
        "messages": [
            {"role": "system", "content": "be brief"},
            {"role": "user", "content": "look it up"},
            assistant_tool_turn(reasoning),
            {"role": "tool", "tool_call_id": "call_1", "content": "found it"},
            {"role": "user", "content": "thanks"}
        ]
    })
}

/// The dialect and policy pairs a Chat client's history reaches.
fn lanes() -> [(CoreReasoningDialect, CoreHistoryReasoning); 9] {
    use CoreHistoryReasoning::{Auto, Preserve, Strip};
    use CoreReasoningDialect::{Deepseek, Openai, Openrouter, Passthrough, RawThinkTag, Vllm};
    [
        (Openai, Auto),
        (Passthrough, Preserve),
        (RawThinkTag, Auto),
        (Openrouter, Auto),
        (Deepseek, Preserve),
        (Vllm, Preserve),
        (Deepseek, Auto),
        (Vllm, Auto),
        (Openai, Strip),
    ]
}

/// The undeclared findings under any message's reasoning members after
/// `client` crosses the ingress and the compat egress on `lane`, with
/// `tamper` applied to the body sent.
fn reasoning_findings(
    client: &Value,
    lane: (CoreReasoningDialect, CoreHistoryReasoning),
    tamper: impl FnOnce(&mut Value),
) -> Vec<String> {
    let mut req = OpenAiIngress
        .parse_request_value(&HeaderMap::new(), client.clone())
        .expect("openai ingress parse");
    let tap = WireTap::admitted();
    req.routectl_internal.wire_tap = Some(tap.clone());
    req.routectl_internal.reasoning_dialect = Some(lane.0);
    req.routectl_internal.history_reasoning = Some(lane.1);
    let mut sent = OpenAiCompatProvider::new(OpenAiCompatConfig::new(
        "openai-compat:test",
        "https://example.invalid/v1",
        "test-key",
    ))
    .normalize_request(&req)
    .expect("openai-compat egress normalize");
    tamper(&mut sent);
    let contents = tap.take_request();
    let edits: Vec<_> = req
        .routectl_internal
        .declared_edits
        .iter()
        .chain(contents.edits(Leg::Request))
        .cloned()
        .collect();
    diff(client, &sent, LaneClass::Fidelity, &edits)
        .findings
        .iter()
        .map(|f| f.path.as_str().to_string())
        .filter(|path| is_reasoning_path(path))
        .collect()
}

/// `/messages/<i>/reasoning...`.
fn is_reasoning_path(path: &str) -> bool {
    let mut segments = path.split('/').skip(1);
    segments.next() == Some("messages")
        && segments.next().is_some()
        && segments
            .next()
            .is_some_and(|key| key.starts_with("reasoning"))
}

#[test]
fn a_tool_conversation_leaves_no_undeclared_reasoning_difference_on_any_lane() {
    for (spelling, reasoning) in spellings() {
        for lane in lanes() {
            // Arrange
            let client = tool_conversation(&reasoning);

            // Act
            let findings = reasoning_findings(&client, lane, |_| {});

            // Assert
            assert!(
                findings.is_empty(),
                "{spelling} on {lane:?}: undeclared {findings:?}"
            );
        }
    }
}

#[test]
fn a_reasoning_value_changed_on_the_wire_is_reported() {
    // Arrange
    let client = tool_conversation(&json!({"reasoning_content": THOUGHT}));
    let lane = (CoreReasoningDialect::Openai, CoreHistoryReasoning::Auto);

    // Act: positive control for the rows above.
    let findings = reasoning_findings(&client, lane, |sent| {
        sent["messages"][2]["reasoning_content"] = json!("something else");
    });

    // Assert
    assert_eq!(findings, ["/messages/2/reasoning_content"]);
}

#[test]
fn reasoning_after_two_lifted_system_turns_is_declared_at_its_client_index() {
    // Arrange: one leading and one mid-conversation system turn, both
    // lifted into the one leading system message on the wire.
    let reasoning = json!({"reasoning_content": THOUGHT});
    let client = json!({
        "model": "m",
        "messages": [
            {"role": "system", "content": "be brief"},
            {"role": "user", "content": "look it up"},
            {"role": "system", "content": "stay brief"},
            assistant_tool_turn(&reasoning),
            {"role": "tool", "tool_call_id": "call_1", "content": "found it"},
            {"role": "user", "content": "thanks"}
        ]
    });

    for lane in lanes() {
        // Act
        let findings = reasoning_findings(&client, lane, |_| {});

        // Assert
        assert!(findings.is_empty(), "{lane:?}: undeclared {findings:?}");
    }
}

#[test]
fn a_message_index_record_that_no_longer_matches_declares_nothing() {
    // Arrange: an extra message appended after the ingress made its record.
    let client = tool_conversation(&json!({"reasoning": THOUGHT}));
    let mut req = OpenAiIngress
        .parse_request_value(&HeaderMap::new(), client.clone())
        .expect("openai ingress parse");
    let mut messages = req.messages.to_vec();
    messages.push(messages[0].clone());
    req.messages = messages.into();
    let tap = WireTap::admitted();
    req.routectl_internal.wire_tap = Some(tap.clone());
    req.routectl_internal.reasoning_dialect = Some(CoreReasoningDialect::Openrouter);

    // Act
    let sent = OpenAiCompatProvider::new(OpenAiCompatConfig::new(
        "openai-compat:test",
        "https://example.invalid/v1",
        "test-key",
    ))
    .normalize_request(&req)
    .expect("normalize");
    let contents = tap.take_request();
    let findings: Vec<String> = diff(
        &client,
        &sent,
        LaneClass::Fidelity,
        contents.edits(Leg::Request),
    )
    .findings
    .iter()
    .map(|f| f.path.as_str().to_string())
    .filter(|path| is_reasoning_path(path))
    .collect();

    // Assert: the rename stays a finding rather than a misplaced declaration.
    assert!(
        contents
            .edits(Leg::Request)
            .iter()
            .all(|e| !e.path().contains("/reasoning")),
        "no reasoning edit declared"
    );
    assert!(
        findings.contains(&"/messages/2/reasoning".to_string()),
        "{findings:?}"
    );
}
