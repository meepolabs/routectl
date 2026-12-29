//! An assistant turn that held nothing but reasoning a Claude upstream is not
//! sent: the turn is left out, and the turns around it keep their order and
//! their tool pairing. Every request runs through the real `ingress_handle`.
//! Upstreams are loopback mocks; no test leaves the host.

use serde_json::{Value, json};
use wiremock::ResponseTemplate;

use super::reply_block_order_e2e_tests::Session;
use super::reply_content_e2e_tests::PARIS;
use crate::ingress::anthropic::AnthropicIngress;
use crate::ingress::openai::OpenAiIngress;
use crate::ingress::openai_responses::ResponsesIngress;

/// Every lane that sends the Messages format, and Converse, which has a
/// format and an assembly of its own.
const LANES: [&str; 5] = [
    "anthropic-api",
    "anthropic-login",
    "anthropic-api-mantle",
    "invoke",
    "converse",
];

#[derive(Clone, Copy, Debug)]
enum Client {
    Responses,
    Chat,
    Messages,
}

/// The body `lane`'s upstream received for `turns` from `client`.
async fn sent(lane: &'static str, client: Client, turns: &Value, streamed: bool) -> Value {
    let refusal = ResponseTemplate::new(400).set_body_json(json!({"error": {"message": "stop"}}));
    let session = Session::with([(lane, refusal)]).await;
    let schema = json!({"type": "object"});
    let (key, tool) = match client {
        Client::Responses => (
            "input",
            json!({"type": "function", "name": "weather", "parameters": schema}),
        ),
        Client::Chat => (
            "messages",
            json!({"type": "function",
                   "function": {"name": "weather", "parameters": schema}}),
        ),
        Client::Messages => (
            "messages",
            json!({"name": "weather", "input_schema": schema}),
        ),
    };
    let mut body = json!({"model": lane, "stream": streamed, "tools": [tool]});
    body[key] = turns.clone();
    if !matches!(client, Client::Responses) {
        body["max_tokens"] = json!(64);
    }
    match client {
        Client::Responses => session.answer(&body, ResponsesIngress).await,
        Client::Chat => session.answer(&body, OpenAiIngress).await,
        Client::Messages => session.answer(&body, AnthropicIngress).await,
    };
    session.upstream_body(lane).await
}

/// Each wire message as its role and what its blocks hold: the text of a text
/// block, or the kind of any other. Both wire formats read the same here.
fn outline(wire: &Value) -> Vec<(String, Vec<String>)> {
    let block = |block: &Value| {
        if let Some(text) = block["text"].as_str() {
            return format!("text:{text}");
        }
        if block["type"] == "tool_use" || block["toolUse"].is_object() {
            return "call".to_owned();
        }
        if block["type"] == "tool_result" || block["toolResult"].is_object() {
            return "result".to_owned();
        }
        block.to_string()
    };
    wire["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .map(|message| {
            let blocks = match &message["content"] {
                Value::String(text) => vec![format!("text:{text}")],
                content => content
                    .as_array()
                    .expect("blocks")
                    .iter()
                    .map(block)
                    .collect(),
            };
            (message["role"].as_str().expect("role").to_owned(), blocks)
        })
        .collect()
}

fn outlined(turns: &[(&str, &[&str])]) -> Vec<(String, Vec<String>)> {
    turns
        .iter()
        .map(|(role, blocks)| {
            let blocks = blocks.iter().map(|block| (*block).to_owned()).collect();
            ((*role).to_owned(), blocks)
        })
        .collect()
}

/// The reasoning items a Responses client sends back, none of which a Claude
/// upstream is sent.
fn reasoning_items() -> [(&'static str, Value); 3] {
    [
        (
            "encrypted",
            json!({"type": "reasoning", "id": "rs_1", "encrypted_content": "ENC",
                   "summary": [{"type": "summary_text", "text": "T"}]}),
        ),
        (
            "plain text",
            json!({"type": "reasoning", "id": "rs_1", "summary": [],
                   "content": [{"type": "reasoning_text", "text": "T"}]}),
        ),
        (
            "summary",
            json!({"type": "reasoning", "summary": [{"type": "summary_text", "text": "T"}]}),
        ),
    ]
}

/// A history position of the reasoning item, and the turns the upstream gets.
type Position = (
    &'static str,
    fn(Value) -> Value,
    &'static [(&'static str, &'static [&'static str])],
);

fn item(role: &str, text: &str) -> Value {
    let kind = if role == "assistant" {
        "output_text"
    } else {
        "input_text"
    };
    json!({"type": "message", "role": role, "content": [{"type": kind, "text": text}]})
}

fn call_and_result() -> [Value; 2] {
    [
        json!({"type": "function_call", "call_id": "call_a", "name": "weather",
               "arguments": PARIS}),
        json!({"type": "function_call_output", "call_id": "call_a", "output": "19 C"}),
    ]
}

const POSITIONS: [Position; 7] = [
    (
        "before the answer",
        |r| {
            json!([
                item("user", "a"),
                r,
                item("assistant", "b"),
                item("user", "c")
            ])
        },
        &[
            ("user", &["text:a"]),
            ("assistant", &["text:b"]),
            ("user", &["text:c"]),
        ],
    ),
    (
        "before an answer with a call",
        |r| {
            let [call, result] = call_and_result();
            json!([item("user", "a"), r, item("assistant", "b"), call, result])
        },
        &[
            ("user", &["text:a"]),
            ("assistant", &["text:b", "call"]),
            ("user", &["result"]),
        ],
    ),
    (
        "in the turn of a call",
        |r| {
            let [call, result] = call_and_result();
            json!([item("user", "a"), r, call, result])
        },
        &[
            ("user", &["text:a"]),
            ("assistant", &["call"]),
            ("user", &["result"]),
        ],
    ),
    (
        "after a call's result",
        |r| {
            let [call, result] = call_and_result();
            json!([item("user", "a"), call, result, r, item("assistant", "b")])
        },
        &[
            ("user", &["text:a"]),
            ("assistant", &["call"]),
            ("user", &["result"]),
            ("assistant", &["text:b"]),
        ],
    ),
    (
        "last",
        |r| json!([item("user", "a"), r]),
        &[("user", &["text:a"])],
    ),
    (
        "first",
        |r| json!([r, item("user", "a")]),
        &[("user", &["text:a"])],
    ),
    (
        "first after a developer item",
        |r| json!([item("developer", "rules"), r, item("user", "a")]),
        &[("user", &["text:a"])],
    ),
];

/// The login lane moves a client's system text into the first user message;
/// that is not what these tests are about.
fn without_reminder(mut turns: Vec<(String, Vec<String>)>) -> Vec<(String, Vec<String>)> {
    for (_, blocks) in &mut turns {
        blocks.retain(|block| !block.contains("<system-reminder>"));
    }
    turns
}

#[tokio::test]
async fn a_turn_of_reasoning_alone_is_left_out_on_every_claude_lane() {
    let mut wrong = Vec::new();
    for lane in LANES {
        for (kind, reasoning) in reasoning_items() {
            for (position, history, expected) in POSITIONS {
                for streamed in [false, true] {
                    // Act
                    let turns = history(reasoning.clone());
                    let wire = sent(lane, Client::Responses, &turns, streamed).await;

                    // Assert
                    let turns = without_reminder(outline(&wire));
                    if turns != outlined(expected) {
                        wrong.push(format!(
                            "{lane}, {kind}, {position}, streamed={streamed}: {turns:?}"
                        ));
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Two user turns that the dropped turn stood between: the Messages lanes
/// send both, as for any other turn the drop takes; Converse joins them.
#[tokio::test]
async fn user_turns_around_a_dropped_turn_both_arrive() {
    let [_, (_, reasoning), _] = reasoning_items();
    for lane in LANES {
        // Act
        let turns = json!([item("user", "a"), reasoning, item("user", "c")]);
        let wire = sent(lane, Client::Responses, &turns, false).await;

        // Assert
        let expected: &[(&str, &[&str])] = if lane == "converse" {
            &[("user", &["text:a", "text:c"])]
        } else {
            &[("user", &["text:a"]), ("user", &["text:c"])]
        };
        assert_eq!(
            without_reminder(outline(&wire)),
            outlined(expected),
            "{lane}"
        );
    }
}

/// A Chat client's turn that held only plain-text reasoning is emptied the
/// same way.
#[tokio::test]
async fn a_chat_turn_of_plain_reasoning_alone_is_left_out() {
    for lane in LANES {
        for content in [Value::Null, json!(""), json!([])] {
            // Act
            let turns = json!([
                {"role": "user", "content": "a"},
                {"role": "assistant", "content": content, "reasoning_content": "T"},
                {"role": "assistant", "content": "b"},
                {"role": "user", "content": "c"},
            ]);
            let wire = sent(lane, Client::Chat, &turns, false).await;

            // Assert
            assert_eq!(
                without_reminder(outline(&wire)),
                outlined(&[
                    ("user", &["text:a"]),
                    ("assistant", &["text:b"]),
                    ("user", &["text:c"]),
                ]),
                "{lane}, content={content}"
            );
        }
    }
}

/// An empty turn a Messages client wrote itself lost nothing here, so it goes
/// out as it came.
#[tokio::test]
async fn an_empty_turn_the_messages_client_wrote_is_sent_as_it_came() {
    for lane in ["anthropic-api", "anthropic-api-mantle", "invoke"] {
        for content in [json!(""), json!([{"type": "text", "text": ""}])] {
            // Arrange
            let turns = json!([
                {"role": "user", "content": "a"},
                {"role": "assistant", "content": content},
                {"role": "user", "content": "c"},
            ]);

            // Act
            let wire = sent(lane, Client::Messages, &turns, false).await;

            // Assert
            assert_eq!(wire["messages"][1]["content"], content, "{lane}");
            assert_eq!(wire["messages"].as_array().expect("messages").len(), 3);
        }
    }
}

/// The text of every block of `wire`'s turns and `system`, in order.
fn texts(wire: &Value) -> String {
    json!([wire["system"], wire["messages"]]).to_string()
}

/// A developer item sent on after the conversation started stands right
/// before the dropped turn. Its text still arrives and no empty turn holds
/// its place: before a user turn it rides in that message, and as the last
/// turn it stays a turn of its own where the lane has one.
#[tokio::test]
async fn a_developer_item_before_a_dropped_turn_does_not_keep_it() {
    let [call, result] = call_and_result();
    let notice = item("developer", "NOTICE");
    for lane in LANES {
        for (kind, reasoning) in reasoning_items() {
            let (asked, answer) = (item("user", "a"), item("assistant", "b"));
            let rows = [
                (
                    "middle",
                    json!([asked, answer, notice, reasoning, item("user", "c")]),
                    1,
                ),
                ("last", json!([asked, notice, reasoning]), 0),
                (
                    "two items",
                    json!([asked, answer, notice, notice, reasoning, item("user", "c")]),
                    1,
                ),
                (
                    "before a result",
                    json!([asked, call, notice, reasoning, result]),
                    1,
                ),
            ];
            for (position, history, answers) in rows {
                // Act
                let wire = sent(lane, Client::Responses, &history, false).await;

                // Assert
                let name = format!("{lane}, {kind}, {position}: {wire}");
                let turns = outline(&wire);
                let kept = turns.iter().filter(|(role, _)| role == "assistant");
                assert_eq!(kept.count(), answers, "{name}");
                let is_empty = |block: &String| block == "text:";
                assert!(
                    !turns.iter().any(|(_, blocks)| blocks.iter().any(is_empty)),
                    "{name}"
                );
                assert!(texts(&wire).contains("NOTICE"), "{name}");
                let before_user =
                    |pair: &[(String, Vec<String>)]| pair[0].0 == "system" && pair[1].0 == "user";
                assert!(!turns.windows(2).any(before_user), "{name}");
            }
        }
    }
}

/// A position's name, the client's turns, and the outline of what is sent.
type SentRow = (
    &'static str,
    Value,
    Vec<(&'static str, &'static [&'static str])>,
);

/// A Messages client places its own system turns, and the format takes one
/// only before an assistant turn or last. An emptied assistant turn right
/// after one is therefore still sent, as one empty text block.
#[tokio::test]
async fn an_emptied_turn_after_a_messages_clients_system_turn_is_still_sent() {
    let user = |text: &str| json!({"role": "user", "content": text});
    let system = json!({"role": "system", "content": "NOTICE"});
    let emptied = json!({"role": "assistant",
                         "content": [{"type": "thinking", "thinking": "T"}]});
    let answer = json!({"role": "assistant", "content": "b"});
    let noted = ("system", &["text:NOTICE"][..]);
    let kept = ("assistant", &["text:"][..]);
    let rows: [SentRow; 3] = [
        (
            "before a user turn",
            json!([user("a"), system, emptied, user("c")]),
            vec![("user", &["text:a"]), noted, kept, ("user", &["text:c"])],
        ),
        (
            "last",
            json!([user("a"), system, emptied]),
            vec![("user", &["text:a"]), noted, kept],
        ),
        (
            "before an answer",
            json!([user("a"), system, emptied, answer, user("c")]),
            vec![
                ("user", &["text:a"]),
                noted,
                kept,
                ("assistant", &["text:b"]),
                ("user", &["text:c"]),
            ],
        ),
    ];
    for lane in ["anthropic-api", "anthropic-api-mantle", "invoke"] {
        for (position, history, expected) in &rows {
            // Act
            let wire = sent(lane, Client::Messages, history, false).await;

            // Assert
            assert_eq!(outline(&wire), outlined(expected), "{lane}, {position}");
        }
    }
}
