//! What becomes of Claude's thinking in a reply that searched, for a Chat
//! client that sent `web_search_options`: what the client gets, and what the
//! next requests of the conversation carry to each target. Every request runs
//! through the real `ingress_handle`. Upstreams are loopback mocks; no test
//! leaves the host.

use routectl_router::HistoryReasoning;
use routectl_testkit::with_capture;
use serde_json::{Value, json};
use wiremock::ResponseTemplate;

use super::chat_search_e2e_tests::{asking, function, served};
use super::chat_search_reply_e2e_tests::from_claude;
use super::codex_search_e2e_tests::{failed, found, text, used};
use super::reply_block_order_e2e_tests::Session;
use super::reply_content_e2e_tests::chat_reply;
use super::zero_detection_tests::{
    BedrockShape, Case, Egress, Ingress, anthropic_complete, anthropic_provider, bedrock_case,
    case, chat_complete, converse_complete, responses_stream,
};
use crate::ingress::openai::OpenAiIngress;

pub(super) const PAGE: &str = "https://example.com/a";
const LOST: &str = "anthropic/thinking_after_search_unsupported";

pub(super) fn thinking(text: &str) -> Value {
    json!({"type": "thinking", "thinking": text, "signature": format!("sig-{text}")})
}

pub(super) fn redacted(data: &str) -> Value {
    json!({"type": "redacted_thinking", "data": data})
}

pub(super) fn call(id: &str) -> Value {
    json!({"type": "tool_use", "id": id, "name": "look", "input": {"q": "x"}})
}

/// What a client can send back to Claude: the signature, or the redacted data.
fn proofs(details: &[Value]) -> Vec<&str> {
    details
        .iter()
        .map(|d| {
            let held = d["signature"].as_str().or_else(|| d["data"].as_str());
            held.expect("a signature or data")
        })
        .collect()
}

/// (row, blocks, proofs kept, text of a whole reply, of a stream, losses)
type ThinkingRow = (
    &'static str,
    Vec<Value>,
    &'static [&'static str],
    &'static str,
    &'static str,
    &'static [&'static str],
);

/// Thinking after the first search is plain text without its signature, and a
/// block that has no text is left out and counted. Thinking before it, and all
/// thinking of a reply that did not search, stays as it is.
#[tokio::test]
async fn thinking_after_a_search_reaches_a_chat_client_as_text_alone() {
    let (one, two) = (thinking("one"), thinking("two"));
    let ran = [used("srvtoolu_1", "q"), found("srvtoolu_1", &[PAGE])];
    let broken = [used("srvtoolu_1", "q"), failed("srvtoolu_1")];
    let around = |before: &[Value], search: &[Value], after: &[Value]| {
        [before, search, after, &[text("Open.")]].concat()
    };
    let unseen = json!({"type": "thinking", "thinking": "", "signature": "sig-unseen"});
    let empty = json!({"type": "thinking", "thinking": "", "signature": ""});
    let rows: Vec<ThinkingRow> = vec![
        (
            "around a search",
            around(std::slice::from_ref(&one), &ran, std::slice::from_ref(&two)),
            &["sig-one"],
            "onetwo",
            "onetwo",
            &[],
        ),
        (
            "after a search alone",
            around(&[], &ran, std::slice::from_ref(&two)),
            &[],
            "two",
            "two",
            &[],
        ),
        (
            "before a search alone",
            around(std::slice::from_ref(&one), &ran, &[]),
            &["sig-one"],
            "",
            "one",
            &[],
        ),
        (
            "after a failed search",
            around(&[], &broken, std::slice::from_ref(&two)),
            &[],
            "two",
            "two",
            &[],
        ),
        (
            "after a search that never ran",
            around(
                std::slice::from_ref(&one),
                &ran[..1],
                std::slice::from_ref(&two),
            ),
            &["sig-one"],
            "onetwo",
            "onetwo",
            &[],
        ),
        (
            "redacted around a search",
            around(&[redacted("early")], &ran, &[redacted("late"), two.clone()]),
            &["early"],
            "two",
            "two",
            &[LOST],
        ),
        (
            "without text after a search",
            around(std::slice::from_ref(&one), &ran, &[unseen]),
            &["sig-one"],
            "",
            "one",
            &[LOST],
        ),
        (
            "without text or signature after a search",
            around(std::slice::from_ref(&one), &ran, &[empty]),
            &["sig-one"],
            "",
            "one",
            &[LOST],
        ),
        (
            "no search",
            around(
                &[one.clone(), text("Hm. ")],
                &[],
                &[redacted("late"), two.clone()],
            ),
            &["sig-one", "late", "sig-two"],
            "",
            "onetwo",
            &[],
        ),
    ];
    for (row, blocks, kept, whole, stream, losses) in &rows {
        for streamed in [false, true] {
            // Act
            let probe = from_claude(blocks, "end_turn", 0, streamed);
            let served = served(&probe).await;

            // Assert
            let context = format!("{row}, streamed={streamed}");
            let reply = chat_reply(&served.client, streamed);
            assert_eq!(proofs(&reply.details), *kept, "{context}");
            let expected = if streamed { stream } else { whole };
            assert_eq!(reply.reasoning, *expected, "{context}");
            assert_eq!(served.losses, *losses, "{context}");
            assert_eq!(served.warnings(), [""; 0], "{context}");
        }
    }

    // Without the option nothing is moved or left out.
    for streamed in [false, true] {
        let blocks = around(
            std::slice::from_ref(&one),
            &ran,
            &[redacted("late"), two.clone()],
        );
        let mut probe = from_claude(&blocks, "end_turn", 0, streamed);
        let body = probe.body.as_object_mut().expect("a body");
        body.remove("web_search_options");

        let served = served(&probe).await;

        let reply = chat_reply(&served.client, streamed);
        let kept = ["sig-one", "late", "sig-two"];
        assert_eq!(proofs(&reply.details), kept, "streamed={streamed}");
        assert_eq!(served.losses, [""; 0], "streamed={streamed}");
    }
}

/// The message a Chat client keeps of a reply, with everything it was sent.
pub(super) fn kept_message(client: &[u8], streamed: bool) -> Value {
    if !streamed {
        let body: Value = serde_json::from_slice(client).expect("completion");
        return body["choices"][0]["message"].clone();
    }
    let reply = chat_reply(client, true);
    let calls: Vec<Value> = reply
        .calls
        .iter()
        .map(|(id, name, arguments)| {
            json!({"id": id, "type": "function",
                   "function": {"name": name, "arguments": arguments}})
        })
        .collect();
    json!({"role": "assistant", "content": reply.content, "reasoning": reply.reasoning,
           "reasoning_details": reply.details, "tool_calls": calls})
}

/// The history a client holds after a turn that searched and called a
/// function, and after the turn that followed it.
async fn histories(streamed: bool) -> [Vec<Value>; 2] {
    let turns = [
        vec![
            thinking("one"),
            used("srvtoolu_1", "PLANTED-QUERY"),
            found("srvtoolu_1", &[PAGE]),
            thinking("AFTER"),
            redacted("LATE-DATA"),
            text("So: "),
            call("toolu_1"),
        ],
        vec![thinking("three"), call("toolu_2")],
    ];
    let mut messages = vec![json!({"role": "user", "content": "hi"})];
    let mut held = Vec::new();
    for (blocks, id) in turns.iter().zip(["toolu_1", "toolu_2"]) {
        let served = served(&from_claude(blocks, "tool_use", 0, streamed)).await;
        messages.push(kept_message(&served.client, streamed));
        messages.push(json!({"role": "tool", "tool_call_id": id, "content": "found it"}));
        held.push(messages.clone());
    }
    held.try_into().expect("two turns")
}

/// Whatever a Claude target must not see of the first turn.
const GONE: [&str; 6] = [
    "AFTER",
    "LATE-DATA",
    "PLANTED-QUERY",
    "srvtoolu",
    "web_search_tool_result",
    "\"annotations\"",
];

/// The warnings of a request but the one about the search tool, which a lane
/// with no search logs for every client that offers one.
fn beside_the_tool<'a>(warned: impl Iterator<Item = &'a str>) -> Vec<&'a str> {
    const ABOUT_THE_TOOL: [&str; 2] = [
        "Responses hosted web search tool withheld",
        "dropping a non-Anthropic tool kind on Converse egress",
    ];
    warned
        .filter(|message| !ABOUT_THE_TOOL.iter().any(|known| message.contains(known)))
        .collect()
}

/// The two requests after a turn that searched hold nothing Claude wrote after
/// the search but its text and calls, on every Claude target, also where the
/// operator keeps unsigned thinking. The second leaves the first as it was.
#[tokio::test]
async fn no_claude_target_is_sent_back_thinking_from_after_a_search() {
    let targets = [
        ("anthropic-api", anthropic_complete()),
        ("anthropic-api-mantle", anthropic_complete()),
        ("invoke", anthropic_complete()),
        ("converse", converse_complete()),
    ];
    for streamed in [false, true] {
        let histories = histories(streamed).await;
        for (target, reply) in &targets {
            for policy in [None, Some(HistoryReasoning::Preserve)] {
                let context = format!("{target}, {policy:?}, streamed={streamed}");
                let mut sent = Vec::new();
                for messages in &histories {
                    // Arrange
                    let session = Session::keeping([(*target, reply.clone())], policy).await;
                    let more = json!({"messages": messages, "model": target,
                                      "tools": [function("look")]});
                    let body = asking(&json!({}), &more, false);

                    // Act
                    let exchange = Box::pin(session.exchange(target, &body, OpenAiIngress));
                    let (_, events) = with_capture(exchange).await;

                    // Assert
                    let warned = events.iter().filter(|e| e.level <= tracing::Level::WARN);
                    let warned = warned.map(|e| e.message.as_str());
                    assert_eq!(beside_the_tool(warned), [""; 0], "{context}");
                    sent.push(session.upstream_body(target).await["messages"].clone());
                }
                let [first, second] = &sent[..] else {
                    panic!("{context}: two requests");
                };
                for body in [first, second] {
                    let wire = body.to_string();
                    for gone in GONE {
                        assert!(!wire.contains(gone), "{context}: {gone} in {wire}");
                    }
                    assert!(wire.contains("So: "), "{context}: {wire}");
                    assert!(wire.contains("sig-one"), "{context}: {wire}");
                }
                assert!(second.to_string().contains("sig-three"), "{context}");
                let (first, second) = (first.as_array(), second.as_array());
                let first = first.expect("messages");
                assert_eq!(
                    &second.expect("messages")[..first.len()],
                    first,
                    "{context}"
                );
            }
        }
    }
}

fn next_on(target: &str, messages: &[Value]) -> Case {
    let more = json!({"messages": messages, "tools": [function("look")]});
    let body = asking(&json!({}), &more, false);
    let bedrock = |shape, reply| {
        let mut probe = bedrock_case("next", shape, body.clone(), reply);
        probe.ingress = Ingress::Chat;
        probe
    };
    match target {
        "bedrock-invoke" => bedrock(BedrockShape::Invoke, anthropic_complete()),
        "bedrock-converse" => bedrock(BedrockShape::Converse, converse_complete()),
        _ => {
            let reply = anthropic_complete();
            let mut probe = case("next", Ingress::Chat, body, reply, anthropic_provider);
            if target == "mantle" {
                probe.egress = Egress::AnthropicMantle;
            }
            probe
        }
    }
}

/// The text a target is not sent is one counted loss of the request, on every
/// Claude target.
#[tokio::test]
async fn the_text_left_out_of_the_next_request_counts_once() {
    let [first, _] = histories(false).await;
    for (target, lane) in [
        ("first party", "anthropic"),
        ("mantle", "anthropic"),
        ("bedrock-invoke", "bedrock-invoke"),
        ("bedrock-converse", "bedrock-converse"),
    ] {
        let served = served(&next_on(target, &first)).await;

        let loss = format!("{lane}/reasoning_plaintext_unsupported");
        let counted = served.losses.iter().filter(|class| **class == loss);
        assert_eq!(counted.count(), 1, "{target}: {:?}", served.losses);
        let warned = beside_the_tool(served.warnings().into_iter());
        assert_eq!(warned, [""; 0], "{target}");
    }
}

/// Later in the conversation a Chat target gets the text the client holds, as
/// far as its settings keep reasoning. OpenAI and Gemini get none of it.
#[tokio::test]
async fn another_target_later_gets_the_text_or_nothing() {
    let gemini = || {
        ResponseTemplate::new(200).set_body_json(json!({
            "candidates": [{"content": {"role": "model", "parts": [{"text": "ok"}]},
                            "finishReason": "STOP", "index": 0}],
            "usageMetadata": {"promptTokenCount": 3, "candidatesTokenCount": 1,
                              "totalTokenCount": 4}}))
    };
    for streamed in [false, true] {
        let [first, _] = histories(streamed).await;
        let rows: [(&str, ResponseTemplate, Option<&str>); 4] = [
            ("chat", chat_complete(), Some("reasoning")),
            (
                "chat-keeping-reasoning",
                chat_complete(),
                Some("reasoning_content"),
            ),
            ("responses", responses_stream(), None),
            ("gemini", gemini(), None),
        ];
        for (target, reply, key) in rows {
            let session = Session::with([(target, reply)]).await;
            let more = json!({"messages": first, "model": target, "tools": [function("look")]});
            let body = asking(&json!({}), &more, false);

            session.exchange(target, &body, OpenAiIngress).await;

            let sent = session.upstream_body(target).await;
            let context = format!("{target}, streamed={streamed}: {sent}");
            match key {
                Some(key) => assert_eq!(sent["messages"][1][key], "oneAFTER", "{context}"),
                None => assert!(!sent.to_string().contains("AFTER"), "{context}"),
            }
            assert!(!sent.to_string().contains("LATE-DATA"), "{context}");
            assert!(!sent.to_string().contains("sig-AFTER"), "{context}");
        }
    }
}
