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

/// The body sent and the undeclared findings under any message's reasoning
/// members after `client` crosses the ingress and the compat egress on
/// `lane`, with `prepare` applied to the parsed request and `tamper` to the
/// body sent.
fn round_trip(
    client: &Value,
    lane: (CoreReasoningDialect, CoreHistoryReasoning),
    prepare: impl FnOnce(&mut routectl_core::ChatRequest),
    tamper: impl FnOnce(&mut Value),
) -> RoundTrip {
    let mut req = OpenAiIngress
        .parse_request_value(&HeaderMap::new(), client.clone())
        .expect("openai ingress parse");
    prepare(&mut req);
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
    let findings = diff(client, &sent, LaneClass::Fidelity, &edits)
        .findings
        .iter()
        .map(|f| f.path.as_str().to_string())
        .filter(|path| is_reasoning_path(path))
        .collect();
    let egress_edits = contents
        .edits(Leg::Request)
        .iter()
        .map(|e| e.path().to_string())
        .filter(|path| is_reasoning_path(path))
        .collect();
    RoundTrip {
        sent,
        findings,
        egress_edits,
    }
}

/// What one round trip produced.
struct RoundTrip {
    /// The body sent upstream.
    sent: Value,
    /// Undeclared differences under a message's reasoning members.
    findings: Vec<String>,
    /// Reasoning paths the egress declared.
    egress_edits: Vec<String>,
}

/// The undeclared findings under any message's reasoning members after
/// `client` crosses the ingress and the compat egress on `lane`, with
/// `tamper` applied to the body sent.
fn reasoning_findings(
    client: &Value,
    lane: (CoreReasoningDialect, CoreHistoryReasoning),
    tamper: impl FnOnce(&mut Value),
) -> Vec<String> {
    round_trip(client, lane, |_| {}, tamper).findings
}

/// The reasoning-shaped members of every message of `body`, each message's
/// sorted by key.
fn reasoning_members(body: &Value) -> Vec<Vec<(String, Value)>> {
    body["messages"]
        .as_array()
        .expect("messages array")
        .iter()
        .map(|msg| {
            let mut members: Vec<(String, Value)> = msg
                .as_object()
                .expect("message object")
                .iter()
                .filter(|(key, _)| key.starts_with("reasoning"))
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect();
            members.sort_by(|a, b| a.0.cmp(&b.0));
            members
        })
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

/// A record that no longer matches `messages` names no message: the egress
/// declares no reasoning edit, sends canonical `reasoning` on a generic
/// lane, and every difference from the client stays a finding.
#[test]
fn a_message_index_record_that_no_longer_matches_declares_nothing() {
    use CoreHistoryReasoning::Auto;
    use CoreReasoningDialect::Openrouter;
    let at = |key: &str| format!("/messages/2/{key}");
    let generic_rows = generic_lanes().into_iter().flat_map(|lane| {
        [
            ("reasoning", lane, vec![]),
            (
                "reasoning_content",
                lane,
                vec![at("reasoning"), at("reasoning_content")],
            ),
            ("both", lane, vec![at("reasoning_content")]),
        ]
    });
    let rows = std::iter::once((
        "reasoning",
        (Openrouter, Auto),
        vec![at("reasoning"), at("reasoning_details")],
    ))
    .chain(generic_rows);
    let spelling = |name: &str| {
        spellings()
            .into_iter()
            .find(|(n, _)| *n == name)
            .map(|(_, reasoning)| reasoning)
            .expect("spelling")
    };
    for (row, lane, want_findings) in rows {
        // Arrange: an extra message appended after the ingress made its record.
        let client = tool_conversation(&spelling(row));
        let append = |req: &mut routectl_core::ChatRequest| {
            let mut messages = req.messages.to_vec();
            messages.push(messages[0].clone());
            req.messages = messages.into();
        };

        // Act
        let out = round_trip(&client, lane, append, |_| {});

        // Assert
        let name = format!("{row} on {lane:?}");
        assert!(
            out.egress_edits.is_empty(),
            "{name}: {:?}",
            out.egress_edits
        );
        let sent_keys: Vec<String> = reasoning_members(&out.sent)[2]
            .iter()
            .map(|(key, _)| key.clone())
            .collect();
        let want_key = if lane.0 == Openrouter {
            "reasoning_details"
        } else {
            "reasoning"
        };
        assert_eq!(sent_keys, [want_key], "{name}");
        let mut findings = out.findings;
        findings.sort();
        assert_eq!(findings, want_findings, "{name}");
    }
}

/// The generic dialects: those that replay prior-turn reasoning under the
/// client's own spelling.
fn generic_lanes() -> [(CoreReasoningDialect, CoreHistoryReasoning); 3] {
    [
        (CoreReasoningDialect::Openai, CoreHistoryReasoning::Auto),
        (
            CoreReasoningDialect::Passthrough,
            CoreHistoryReasoning::Preserve,
        ),
        (
            CoreReasoningDialect::RawThinkTag,
            CoreHistoryReasoning::Auto,
        ),
    ]
}

/// The dialects that send prior-turn reasoning as `reasoning_content`.
fn reasoning_content_lanes() -> [(CoreReasoningDialect, CoreHistoryReasoning); 2] {
    [
        (
            CoreReasoningDialect::Deepseek,
            CoreHistoryReasoning::Preserve,
        ),
        (CoreReasoningDialect::Vllm, CoreHistoryReasoning::Preserve),
    ]
}

fn members(pairs: &[(&str, &str)]) -> Vec<(String, Value)> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_string(), json!(value)))
        .collect()
}

/// The pad a tool-call turn with no reasoning text carries.
const PAD: &str = " ";

fn tool_call_turn(call: usize, reasoning: &Value) -> Value {
    let mut turn = assistant_tool_turn(reasoning);
    turn["tool_calls"][0]["id"] = json!(format!("call_{call}"));
    turn
}

fn tool_result(call: usize) -> Value {
    json!({"role": "tool", "tool_call_id": format!("call_{call}"), "content": "found it"})
}

/// A Chat body: a system turn, a user turn, then one assistant tool-call
/// turn per entry of `turns` (each followed by its tool result), so turn
/// `n` of `turns` sits at client index `2 + 2n`.
fn history(turns: &[Value]) -> Value {
    let mut messages = vec![
        json!({"role": "system", "content": "be brief"}),
        json!({"role": "user", "content": "look it up"}),
    ];
    for (n, reasoning) in turns.iter().enumerate() {
        messages.push(tool_call_turn(n + 1, reasoning));
        messages.push(tool_result(n + 1));
    }
    json!({"model": "m", "messages": messages})
}

fn both(text: &str) -> Value {
    json!({"reasoning": text, "reasoning_content": text})
}

fn pad() -> Value {
    json!({"reasoning_content": PAD})
}

/// The reasoning members expected on each message of `history(turns)` when
/// every turn goes out under `reasoning_content` alone.
fn reasoning_content_only(turns: &[&str]) -> Vec<Vec<(String, Value)>> {
    let mut want = vec![vec![], vec![]];
    for text in turns {
        want.push(members(&[("reasoning_content", text)]));
        want.push(vec![]);
    }
    want
}

/// Histories a client that replays prior reasoning under both keys sends:
/// several both-key turns and one tool-call turn carrying only a pad under
/// `reasoning_content`, last or between them. Each row is the turns and the
/// text each sends.
fn both_key_histories() -> [(&'static str, Vec<Value>, Vec<&'static str>); 2] {
    [
        (
            "pad turn last",
            vec![both("one"), both("two"), both("three"), pad()],
            vec!["one", "two", "three", PAD],
        ),
        (
            "pad turn before a both-key turn",
            vec![both("one"), pad(), both("three")],
            vec!["one", PAD, "three"],
        ),
    ]
}

#[test]
fn generic_lanes_send_each_both_key_turn_under_reasoning_content_alone() {
    for (row, turns, texts) in both_key_histories() {
        for lane in generic_lanes() {
            // Arrange
            let client = history(&turns);

            // Act
            let out = round_trip(&client, lane, |_| {}, |_| {});

            // Assert
            let name = format!("{row} on {lane:?}");
            assert_eq!(
                reasoning_members(&out.sent),
                reasoning_content_only(&texts),
                "{name}"
            );
            assert!(
                out.findings.is_empty(),
                "{name}: undeclared {:?}",
                out.findings
            );
        }
    }
}

#[test]
fn reasoning_content_lanes_declare_each_removed_reasoning_key_at_its_own_message() {
    for (row, turns, texts) in both_key_histories() {
        for lane in reasoning_content_lanes() {
            // Arrange
            let client = history(&turns);

            // Act
            let out = round_trip(&client, lane, |_| {}, |_| {});

            // Assert
            let name = format!("{row} on {lane:?}");
            assert_eq!(
                reasoning_members(&out.sent),
                reasoning_content_only(&texts),
                "{name}"
            );
            assert!(
                out.findings.is_empty(),
                "{name}: undeclared {:?}",
                out.findings
            );
        }
    }
}

#[test]
fn a_one_key_client_keeps_its_key_on_every_turn_of_a_multi_turn_history() {
    let rows = [
        ("reasoning", "reasoning", "reasoning"),
        (
            "reasoning_content",
            "reasoning_content",
            "reasoning_content",
        ),
    ];
    for (row, key, generic_key) in rows {
        let lanes = generic_lanes()
            .into_iter()
            .map(|lane| (lane, generic_key))
            .chain(
                reasoning_content_lanes()
                    .into_iter()
                    .map(|lane| (lane, "reasoning_content")),
            );
        for (lane, sent_key) in lanes {
            // Arrange
            let client = history(&[json!({key: "one"}), json!({key: "two"})]);

            // Act
            let out = round_trip(&client, lane, |_| {}, |_| {});

            // Assert
            let name = format!("{row} on {lane:?}");
            let sent = reasoning_members(&out.sent);
            assert_eq!(sent[2], members(&[(sent_key, "one")]), "{name}");
            assert_eq!(sent[4], members(&[(sent_key, "two")]), "{name}");
            assert!(
                out.findings.is_empty(),
                "{name}: undeclared {:?}",
                out.findings
            );
        }
    }
}

#[test]
fn a_turn_whose_two_keys_disagree_goes_out_under_reasoning_content_with_the_reasoning_value() {
    for lane in generic_lanes() {
        // Arrange
        let client = history(&[
            json!({"reasoning": "kept", "reasoning_content": "other"}),
            both("two"),
        ]);

        // Act
        let out = round_trip(&client, lane, |_| {}, |_| {});

        // Assert
        let name = format!("{lane:?}");
        let sent = reasoning_members(&out.sent);
        assert_eq!(sent[2], members(&[("reasoning_content", "kept")]), "{name}");
        assert_eq!(sent[4], members(&[("reasoning_content", "two")]), "{name}");
        assert!(
            out.findings.is_empty(),
            "{name}: undeclared {:?}",
            out.findings
        );
    }
}

/// One `reasoning.text` entry per streamed chunk, each with its own index
/// and id, the shape the openai-compat stream lift hands a Chat client.
fn split_text_details(parts: &[&str]) -> Value {
    parts
        .iter()
        .enumerate()
        .map(|(index, text)| {
            json!({"type": "reasoning.text", "id": format!("rd-{index}"),
                   "format": "deepseek-v1", "index": index, "text": text})
        })
        .collect()
}

/// A client replaying `reasoning_details` to a `reasoning_content` lane is
/// lowered to one joined string. The array's removal is explained only when
/// the string carries every entry: all text, and equal to the joined text.
/// Anything else (an opaque entry, or a sibling key whose text differs from
/// the array's) leaves the missing array as a finding.
#[test]
fn a_lowered_reasoning_details_array_is_explained_only_when_nothing_is_lost() {
    let encrypted = json!({"type": "reasoning.encrypted", "id": "rd-x",
                           "format": "deepseek-v1", "index": 2, "data": "b3BhcXVl"});
    let mut with_encrypted = split_text_details(&["I should ", "call lookup"]);
    with_encrypted
        .as_array_mut()
        .expect("array")
        .push(encrypted.clone());
    let encrypted_only = encrypted;
    let mut signed = split_text_details(&["I should call lookup"]);
    signed[0]["signature"] = json!("c2lnbmVk");
    let mut summary = split_text_details(&["I should call lookup"]);
    summary[0]["type"] = json!("reasoning.summary");
    let rows: [(&str, Value, &[&str]); 9] = [
        (
            "text entries split per chunk",
            json!({"reasoning_details": split_text_details(&["I should ", "call ", "lookup"])}),
            &[],
        ),
        (
            "an encrypted entry beside the text",
            json!({"reasoning_details": with_encrypted.clone()}),
            &["/messages/2/reasoning_details"],
        ),
        (
            "a text entry carrying a signature",
            json!({"reasoning_details": signed}),
            &["/messages/2/reasoning_details"],
        ),
        (
            "a summary entry",
            json!({"reasoning_details": summary}),
            &["/messages/2/reasoning_details"],
        ),
        (
            "an encrypted entry beside a reasoning key",
            json!({"reasoning": THOUGHT, "reasoning_details": with_encrypted}),
            &["/messages/2/reasoning_details"],
        ),
        (
            "a reasoning key carrying the same text",
            json!({"reasoning": THOUGHT,
                   "reasoning_details": split_text_details(&["I should ", "call lookup"])}),
            &[],
        ),
        (
            "a reasoning key beside text entries holding no text",
            json!({"reasoning": THOUGHT, "reasoning_details": split_text_details(&["", ""])}),
            &[],
        ),
        (
            "a reasoning key beside only an encrypted entry",
            json!({"reasoning": THOUGHT, "reasoning_details": [encrypted_only]}),
            &["/messages/2/reasoning_details"],
        ),
        (
            "a reasoning_content key carrying other text",
            json!({"reasoning_content": THOUGHT,
                   "reasoning_details": split_text_details(&["something else"])}),
            &["/messages/2/reasoning_details"],
        ),
    ];
    let lanes = [
        (
            CoreReasoningDialect::Deepseek,
            CoreHistoryReasoning::Preserve,
        ),
        (CoreReasoningDialect::Vllm, CoreHistoryReasoning::Preserve),
    ];
    for (row, reasoning, want) in rows {
        for lane in lanes {
            // Arrange
            let client = tool_conversation(&reasoning);

            // Act
            let findings = reasoning_findings(&client, lane, |_| {});

            // Assert
            assert_eq!(findings, want, "{row} on {lane:?}");
        }
    }
}
