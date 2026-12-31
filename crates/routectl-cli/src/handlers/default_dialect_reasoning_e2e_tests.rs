//! Reasoning from a Chat provider left on the default `reasoning_dialect`:
//! what each client is shown of it. Every request runs through the real
//! `ingress_handle`. Upstreams are loopback mocks; no test leaves the host.

use routectl_router::{ModelEntry, ReasoningDialect};
use serde_json::{Value, json};
use wiremock::ResponseTemplate;

use super::reply_block_order_e2e_tests::Session;
use super::reply_content_e2e_tests::{
    PARIS, TEXT, THOUGHT, chat_chunk, chat_reply, chat_whole, messages_reply, responses_reply,
};
use super::zero_detection_tests::{
    ALIAS, Case, Ingress, case, chat_provider, event_payloads, serve, sse, sse_response,
};
use crate::ingress::anthropic::AnthropicIngress;
use crate::ingress::openai::OpenAiIngress;
use crate::ingress::openai_responses::ResponsesIngress;

pub(super) const TYPED: [Ingress; 2] = [Ingress::Anthropic, Ingress::Responses];

pub(super) fn weather_call() -> Value {
    json!({"id": "call_a", "type": "function",
           "function": {"name": "weather", "arguments": PARIS}})
}

/// A reply that is `deltas` when streamed, and `message` when whole.
pub(super) fn reply(
    streamed: bool,
    message: Value,
    deltas: &[Value],
    finish: &str,
) -> ResponseTemplate {
    if !streamed {
        let mut message = message;
        message["role"] = json!("assistant");
        return chat_whole(message, finish);
    }
    let mut frames: Vec<_> = deltas
        .iter()
        .map(|delta| chat_chunk(delta.clone(), None))
        .collect();
    frames.push(chat_chunk(json!({}), Some(finish)));
    let usage = json!({"id": "c1", "object": "chat.completion.chunk", "created": 1, "model": "m",
        "choices": [], "usage": {"prompt_tokens": 3, "completion_tokens": 1, "total_tokens": 4}});
    frames.push((None, usage));
    sse_response(sse(&frames, true))
}

/// A reply of reasoning under `key`, text, and a call when `calls`; a
/// streamed one sends the reasoning in two deltas.
pub(super) fn reasoned(streamed: bool, key: &str, calls: bool) -> ResponseTemplate {
    let mut message = json!({"role": "assistant", "content": TEXT});
    message[key] = json!(THOUGHT);
    let (head, tail) = THOUGHT.split_at(7);
    let mut first = json!({"role": "assistant"});
    first[key] = json!(head);
    let mut second = json!({});
    second[key] = json!(tail);
    let mut deltas = vec![first, second, json!({"content": TEXT})];
    if calls {
        message["tool_calls"] = json!([weather_call()]);
        let mut call = weather_call();
        call["index"] = json!(0);
        deltas.push(json!({"tool_calls": [call]}));
    }
    let finish = if calls { "tool_calls" } else { "stop" };
    reply(streamed, message, &deltas, finish)
}

/// `client`'s request for the turns `history`, in the client's own format.
pub(super) fn body(client: Ingress, model: &str, history: &Value, streamed: bool) -> Value {
    let schema = json!({"type": "object"});
    match client {
        Ingress::Anthropic => json!({"model": model, "max_tokens": 64, "messages": history,
            "stream": streamed, "tools": [{"name": "weather", "input_schema": schema}]}),
        Ingress::Chat => json!({"model": model, "max_tokens": 64, "messages": history,
            "stream": streamed, "tools": [{"type": "function",
                "function": {"name": "weather", "parameters": schema}}]}),
        Ingress::Responses => json!({"model": model, "input": history, "stream": streamed,
            "tools": [{"type": "function", "name": "weather", "parameters": schema}]}),
    }
}

pub(super) fn user(client: Ingress) -> Value {
    if client == Ingress::Responses {
        return json!({"type": "message", "role": "user",
                      "content": [{"type": "input_text", "text": "hi"}]});
    }
    json!({"role": "user", "content": "hi"})
}

/// One request of `client` to a model on `dialect`.
pub(super) fn asked(
    client: Ingress,
    model: fn() -> ModelEntry,
    streamed: bool,
    upstream: ResponseTemplate,
) -> Case {
    let request = body(client, ALIAS, &json!([user(client)]), streamed);
    let mut probe = case("reasoning", client, request, upstream, chat_provider);
    probe.model = model;
    probe
}

pub(super) fn default_model() -> ModelEntry {
    ModelEntry::new(super::zero_detection_tests::PROVIDER, "upstream")
}

/// The text of a Responses reasoning item's parts, its summary first, or its
/// encrypted content when it holds no text.
fn reasoning_item(item: &Value) -> String {
    let parts = ["summary", "content"].map(|key| item[key].as_array().into_iter().flatten());
    let texts: Vec<&str> = parts
        .into_iter()
        .flatten()
        .map(|part| part["text"].as_str().expect("text"))
        .collect();
    if texts.is_empty() && item["encrypted_content"].is_string() {
        return "encrypted".to_owned();
    }
    format!("reasoning:{}", texts.join("|"))
}

/// What a Messages or Responses client is shown of a reply, one entry a
/// block or item, and its closing reason and token counts.
pub(super) fn shown(
    client: Ingress,
    reply: &[u8],
    streamed: bool,
) -> (Vec<String>, String, [Value; 2]) {
    if client == Ingress::Anthropic {
        let (blocks, stop, usage) = messages_reply(reply, streamed);
        let blocks = blocks
            .iter()
            .map(|block| match block["type"].as_str().expect("type") {
                "thinking" => format!("reasoning:{}", block["thinking"].as_str().expect("text")),
                "text" => format!("text:{}", block["text"].as_str().expect("text")),
                "redacted_thinking" => "encrypted".to_owned(),
                other => other.replace("tool_use", "call"),
            })
            .collect();
        let counts = [
            usage["input_tokens"].clone(),
            usage["output_tokens"].clone(),
        ];
        return (blocks, stop.as_str().expect("stop").to_owned(), counts);
    }
    let (items, status, usage) = responses_reply(reply, streamed);
    let items = items
        .iter()
        .map(|item| {
            let texts = |key: &str| -> Vec<&str> {
                let parts = item["content"].as_array().expect("content");
                parts
                    .iter()
                    .map(|part| part[key].as_str().expect("text"))
                    .collect()
            };
            match item["type"].as_str().expect("type") {
                "reasoning" => reasoning_item(item),
                "message" => format!("text:{}", texts("text").join("|")),
                other => other.replace("function_call", "call"),
            }
        })
        .collect();
    let counts = [
        usage["input_tokens"].clone(),
        usage["output_tokens"].clone(),
    ];
    (items, status.as_str().expect("status").to_owned(), counts)
}

/// Both spellings of the reasoning a host sends reach a Messages and a
/// Responses client once, before the answer, as one block however many deltas
/// it came in, with the finish and the token counts of the reply.
#[tokio::test]
async fn typed_clients_are_shown_the_reasoning_before_the_answer() {
    for client in TYPED {
        for key in ["reasoning_content", "reasoning"] {
            for calls in [false, true] {
                for streamed in [false, true] {
                    // Act
                    let upstream = reasoned(streamed, key, calls);
                    let (_, reply) = serve(&asked(client, default_model, streamed, upstream)).await;

                    // Assert
                    let name = format!("{client:?} {key} calls={calls} streamed={streamed}");
                    let (blocks, finish, counts) = shown(client, &reply, streamed);
                    let mut expected = vec![format!("reasoning:{THOUGHT}"), format!("text:{TEXT}")];
                    if calls {
                        expected.push("call".to_owned());
                    }
                    assert_eq!(blocks, expected, "{name}");
                    let ended = match (client, calls) {
                        (Ingress::Anthropic, false) => "end_turn",
                        (Ingress::Anthropic, true) => "tool_use",
                        _ => "completed",
                    };
                    assert_eq!(finish, ended, "{name}");
                    assert_eq!(counts, [json!(3), json!(1)], "{name}");
                }
            }
        }
    }
}

/// One reply shape: its name, the whole message, the same as deltas, and what
/// a typed client is shown of either.
struct Shape {
    name: &'static str,
    message: Value,
    deltas: Vec<Value>,
    expected: &'static [&'static str],
}

fn shapes() -> Vec<Shape> {
    let details = |text: &str| {
        json!([{"type": "reasoning.text", "id": "h1", "index": 0,
        "format": "openai-responses-v1", "text": text}])
    };
    let same = |name, message: Value, expected: &'static [&'static str]| Shape {
        name,
        deltas: vec![message.clone()],
        message,
        expected,
    };
    vec![
        same("no reasoning", json!({"content": "x"}), &["text:x"]),
        same(
            "null",
            json!({"content": "x", "reasoning_content": null}),
            &["text:x"],
        ),
        same(
            "empty",
            json!({"content": "x", "reasoning_content": ""}),
            &["text:x"],
        ),
        same(
            "both keys",
            json!({"content": "x", "reasoning": "r", "reasoning_content": "rc"}),
            &["reasoning:r", "text:x"],
        ),
        same(
            "reasoning null beside the other key",
            json!({"content": "x", "reasoning": null, "reasoning_content": "rc"}),
            &["reasoning:rc", "text:x"],
        ),
        same(
            "reasoning alone",
            json!({"content": null, "reasoning_content": "r"}),
            &["reasoning:r"],
        ),
        same(
            "the host's own details beside it",
            json!({"content": "x", "reasoning": "r", "reasoning_details": details("r")}),
            &["reasoning:r", "text:x"],
        ),
        Shape {
            name: "a call alone",
            message: json!({"content": null, "reasoning_content": "r",
                            "tool_calls": [weather_call()]}),
            deltas: vec![
                json!({"reasoning_content": "r"}),
                json!({"tool_calls": [{"index": 0, "id": "call_a", "type": "function",
                       "function": {"name": "weather", "arguments": PARIS}}]}),
            ],
            expected: &["reasoning:r", "call"],
        },
        Shape {
            name: "the host's own details after plain reasoning",
            message: json!({"content": "x", "reasoning": "one two",
                            "reasoning_details": details("one two")}),
            deltas: vec![
                json!({"reasoning": "one "}),
                json!({"reasoning": "two"}),
                json!({"reasoning_details": details("one two")}),
                json!({"content": "x"}),
            ],
            expected: &["reasoning:one two", "text:x"],
        },
        Shape {
            name: "the host's details go on where plain reasoning stopped",
            message: json!({"content": "x", "reasoning_details": details("one two")}),
            deltas: vec![
                json!({"reasoning": "one "}),
                json!({"reasoning": "two", "reasoning_details": details("two")}),
                json!({"content": "x"}),
            ],
            expected: &["reasoning:one two", "text:x"],
        },
        Shape {
            name: "the host's own details before plain reasoning",
            message: json!({"content": "x", "reasoning": "one two",
                            "reasoning_details": details("one two")}),
            deltas: vec![
                json!({"reasoning_details": details("one two")}),
                json!({"reasoning": "one "}),
                json!({"reasoning": "two"}),
                json!({"content": "x"}),
            ],
            expected: &["reasoning:one two", "text:x"],
        },
        Shape {
            name: "details that hold a part of the plain reasoning",
            message: json!({"content": "x", "reasoning": "one two",
                            "reasoning_details": details("one ")}),
            deltas: vec![
                json!({"reasoning_details": details("one ")}),
                json!({"reasoning": "one two"}),
                json!({"content": "x"}),
            ],
            expected: &["reasoning:one two", "text:x"],
        },
        Shape {
            name: "details that say something else",
            message: json!({"content": "x", "reasoning": "two",
                            "reasoning_details": details("one ")}),
            deltas: vec![
                json!({"reasoning_details": details("one ")}),
                json!({"reasoning": "two"}),
                json!({"content": "x"}),
            ],
            expected: &["reasoning:one two", "text:x"],
        },
        Shape {
            name: "details that repeat it after the answer, in small parts",
            message: json!({"content": "x", "reasoning": "one two",
                            "reasoning_details": details("one two")}),
            deltas: vec![
                json!({"reasoning": "one two"}),
                json!({"content": "x"}),
                json!({"reasoning_details": details("o")}),
                json!({"reasoning_details": details("ne ")}),
                json!({"reasoning_details": details("two")}),
            ],
            expected: &["reasoning:one two", "text:x"],
        },
        Shape {
            name: "both forms in every chunk",
            message: json!({"content": "x", "reasoning": "one two",
                            "reasoning_details": details("one two")}),
            deltas: vec![
                json!({"reasoning": "one ", "reasoning_details": details("one ")}),
                json!({"reasoning": "two", "reasoning_details": details("two")}),
                json!({"content": "x"}),
            ],
            expected: &["reasoning:one two", "text:x"],
        },
        Shape {
            name: "plain reasoning that only begins like the details",
            message: json!({"content": "x", "reasoning": "The next",
                            "reasoning_details": details("The user wants")}),
            deltas: vec![
                json!({"reasoning_details": details("The user wants")}),
                json!({"reasoning": "The"}),
                json!({"reasoning": " next"}),
                json!({"content": "x"}),
            ],
            expected: &["reasoning:The user wantsThe next", "text:x"],
        },
        Shape {
            name: "non-ASCII text split at other places",
            message: json!({"content": "x", "reasoning": "h\u{e9}llo \u{4e16}\u{754c}",
                            "reasoning_details": details("h\u{e9}llo \u{4e16}\u{754c}")}),
            deltas: vec![
                json!({"reasoning": "h\u{e9}llo \u{4e16}"}),
                json!({"reasoning_details": details("h\u{e9}")}),
                json!({"reasoning": "\u{754c}"}),
                json!({"reasoning_details": details("llo \u{4e16}\u{754c}")}),
                json!({"content": "x"}),
            ],
            expected: &["reasoning:h\u{e9}llo \u{4e16}\u{754c}", "text:x"],
        },
        Shape {
            name: "plain, details, then plain that goes on",
            message: json!({"content": "x", "reasoning": "one two three",
                            "reasoning_details": details("one two")}),
            deltas: vec![
                json!({"reasoning": "one two"}),
                json!({"reasoning_details": details("one two")}),
                json!({"reasoning": " three"}),
                json!({"content": "x"}),
            ],
            expected: &["reasoning:one two three", "text:x"],
        },
        same(
            "an entry whose text sits under summary alone",
            json!({"content": "x", "reasoning": "r", "reasoning_details": [
                {"type": "reasoning.summary", "index": 0, "format": "openai-responses-v1",
                 "summary": "r"}]}),
            &["reasoning:r", "text:x"],
        ),
        same(
            "an entry of no named format",
            json!({"content": "x", "reasoning": "r", "reasoning_details": [
                {"type": "reasoning.text", "index": 0, "text": "r"}]}),
            &["reasoning:r", "text:x"],
        ),
    ]
}

/// `blocks` with neighbouring reasoning as one entry: a host's own entry may
/// continue the reasoning lifted before it as a block of its own.
fn joined(blocks: Vec<String>) -> Vec<String> {
    let mut joined: Vec<String> = Vec::new();
    for block in blocks {
        match (joined.last_mut(), block.strip_prefix("reasoning:")) {
            (Some(last), Some(more)) if last.starts_with("reasoning:") => last.push_str(more),
            _ => joined.push(block),
        }
    }
    joined
}

#[tokio::test]
async fn each_reply_shape_shows_its_reasoning_once() {
    for client in TYPED {
        for streamed in [false, true] {
            for shape in shapes() {
                // Act
                let upstream = reply(streamed, shape.message, &shape.deltas, "stop");
                let (_, reply) = serve(&asked(client, default_model, streamed, upstream)).await;

                // Assert
                assert_eq!(
                    joined(shown(client, &reply, streamed).0),
                    shape.expected,
                    "{client:?} {} streamed={streamed}",
                    shape.name
                );
            }
        }
    }
}

/// Reasoning that comes after a part of the answer is a block of its own, at
/// its place, for a Messages client. A Responses client gets each item as it
/// happened; the closing response lists the reasoning first.
#[tokio::test]
async fn reasoning_after_text_is_a_block_of_its_own() {
    let deltas = [
        json!({"reasoning_content": "a"}),
        json!({"reasoning_content": "b"}),
        json!({"content": "x"}),
        json!({"reasoning_content": "c"}),
        json!({"content": "y"}),
    ];

    // Act
    let upstream = reply(true, json!({}), &deltas, "stop");
    let (_, messages) = serve(&asked(Ingress::Anthropic, default_model, true, upstream)).await;
    let upstream = reply(true, json!({}), &deltas, "stop");
    let (_, responses) = serve(&asked(Ingress::Responses, default_model, true, upstream)).await;

    // Assert
    assert_eq!(
        shown(Ingress::Anthropic, &messages, true).0,
        ["reasoning:ab", "text:x", "reasoning:c", "text:y"]
    );
    let done: Vec<String> = event_payloads(&responses)
        .iter()
        .filter(|event| event["type"] == "response.output_item.done")
        .map(|event| {
            event["item"]["content"][0]["text"]
                .as_str()
                .expect("text")
                .to_owned()
        })
        .collect();
    assert_eq!(done, ["ab", "x", "c", "y"]);
}

/// A reply of several choices shows a one-answer client the reasoning of the
/// choice it is shown, and none of the other's.
#[tokio::test]
async fn several_choices_keep_their_reasoning_apart() {
    for client in TYPED {
        // Arrange
        let frame = |index: u32, delta: Value, finish: Value| {
            (
                None,
                json!({"id": "c1", "object": "chat.completion.chunk", "created": 1,
                "model": "m",
                "choices": [{"index": index, "delta": delta, "finish_reason": finish}]}),
            )
        };
        let frames = [
            frame(0, json!({"reasoning_content": "zero"}), Value::Null),
            frame(1, json!({"reasoning_content": "one"}), Value::Null),
            frame(1, json!({"content": "y"}), json!("stop")),
            frame(0, json!({"reasoning_content": " more"}), Value::Null),
            frame(0, json!({"content": "x"}), json!("stop")),
        ];

        // Act
        let upstream = sse_response(sse(&frames, true));
        let (_, reply) = serve(&asked(client, default_model, true, upstream)).await;

        // Assert
        assert_eq!(
            shown(client, &reply, true).0,
            ["reasoning:zero more", "text:x"],
            "{client:?}"
        );
    }
}

/// A reasoning value of another type is refused as before, for every client;
/// the same reply with text there is served.
#[tokio::test]
async fn a_reasoning_value_that_is_no_text_is_refused() {
    for client in [Ingress::Anthropic, Ingress::Responses, Ingress::Chat] {
        for (value, expected) in [
            (json!("r"), 200),
            (json!(7), 502),
            (json!({"text": "r"}), 502),
            (json!(["r"]), 502),
        ] {
            // Arrange
            let message = json!({"content": "x", "reasoning_content": value});
            let session = Session::with([("chat", reply(false, message, &[], "stop"))]).await;
            let request = body(client, "chat", &json!([user(client)]), false);

            // Act
            let (status, _) = answer(&session, client, &request).await;

            // Assert
            assert_eq!(status, expected, "{client:?} {value}");
        }
    }
}

pub(super) async fn answer(session: &Session, client: Ingress, request: &Value) -> (u16, Vec<u8>) {
    match client {
        Ingress::Anthropic => session.answer(request, AnthropicIngress).await,
        Ingress::Chat => session.answer(request, OpenAiIngress).await,
        Ingress::Responses => session.answer(request, ResponsesIngress).await,
    }
}

/// A Chat client gets the host's reasoning under `reasoning` alone, once, and
/// no typed copy: the members of its reply are exactly these.
#[tokio::test]
async fn a_chat_client_gets_the_plain_reasoning_alone() {
    for key in ["reasoning_content", "reasoning"] {
        // Act
        let whole = asked(
            Ingress::Chat,
            default_model,
            false,
            reasoned(false, key, true),
        );
        let (_, whole) = serve(&whole).await;
        let streamed = asked(
            Ingress::Chat,
            default_model,
            true,
            reasoned(true, key, true),
        );
        let (_, streamed) = serve(&streamed).await;

        // Assert
        let whole: Value = serde_json::from_slice(&whole).expect("completion");
        assert_eq!(
            whole["choices"][0]["message"],
            json!({"role": "assistant", "content": TEXT, "reasoning": THOUGHT,
                   "tool_calls": [weather_call()]}),
            "{key}"
        );
        let deltas: Vec<Value> = event_payloads(&streamed)
            .iter()
            .filter_map(|chunk| {
                chunk["choices"]
                    .get(0)
                    .map(|choice| choice["delta"].clone())
            })
            .collect();
        let mut call = weather_call();
        call["index"] = json!(0);
        assert_eq!(
            deltas,
            [
                json!({"role": "assistant", "reasoning": "compare"}),
                json!({"reasoning": " them"}),
                json!({"content": TEXT}),
                json!({"tool_calls": [call]}),
                json!({}),
            ],
            "{key}"
        );
    }
}

pub(super) fn deepseek() -> ModelEntry {
    default_model().with_reasoning_dialect(ReasoningDialect::Deepseek)
}
pub(super) fn vllm() -> ModelEntry {
    default_model().with_reasoning_dialect(ReasoningDialect::Vllm)
}
fn passthrough() -> ModelEntry {
    default_model().with_reasoning_dialect(ReasoningDialect::Passthrough)
}
fn openrouter() -> ModelEntry {
    default_model().with_reasoning_dialect(ReasoningDialect::Openrouter)
}
fn raw_think_tag() -> ModelEntry {
    default_model().with_reasoning_dialect(ReasoningDialect::RawThinkTag)
}

/// A dialect's name, a model on it, and whether it lifts plain reasoning.
type DialectRow = (&'static str, fn() -> ModelEntry, bool);

/// What each client is shown on the other dialects: `deepseek` and `vllm` one
/// block to a Messages or Responses client, the rest nothing of a plain
/// member. A Chat client gets a typed copy on the first
/// two alone, beside the plain text on a stream and in its place in a whole
/// reply; `raw-think-tag` streams it no plain member.
#[tokio::test]
async fn what_the_other_dialects_show() {
    let answer = format!("text:{TEXT}");
    let rows: [DialectRow; 5] = [
        ("deepseek", deepseek, true),
        ("vllm", vllm, true),
        ("passthrough", passthrough, false),
        ("openrouter", openrouter, false),
        ("raw-think-tag", raw_think_tag, false),
    ];
    for (dialect, model, lifts) in rows {
        for streamed in [false, true] {
            // Act
            let upstream = || reasoned(streamed, "reasoning_content", false);
            let (_, messages) =
                serve(&asked(Ingress::Anthropic, model, streamed, upstream())).await;
            let (_, responses) =
                serve(&asked(Ingress::Responses, model, streamed, upstream())).await;
            let (_, chat) = serve(&asked(Ingress::Chat, model, streamed, upstream())).await;

            // Assert
            let name = format!("{dialect} streamed={streamed}");
            let mut expected: Vec<&str> = Vec::new();
            if lifts {
                expected.push("reasoning:compare them");
            }
            expected.push(&answer);
            assert_eq!(
                shown(Ingress::Anthropic, &messages, streamed).0,
                expected,
                "{name}"
            );
            assert_eq!(
                shown(Ingress::Responses, &responses, streamed).0,
                expected,
                "{name}"
            );
            let chat = chat_reply(&chat, streamed);
            let typed_copies = match (lifts, streamed) {
                (false, _) => 0,
                (true, false) => 1,
                (true, true) => 2,
            };
            assert_eq!(chat.details.len(), typed_copies, "{name}");
            let has_plain = if streamed {
                dialect != "raw-think-tag"
            } else {
                !lifts
            };
            assert_eq!(
                chat.reasoning,
                if has_plain { THOUGHT } else { "" },
                "{name}"
            );
        }
    }
}

/// The host's details in one run and plain reasoning after a part of the
/// answer: both are shown, each at its place.
#[tokio::test]
async fn plain_reasoning_after_the_answer_is_shown_beside_earlier_details() {
    // Arrange
    let entry = json!([{"type": "reasoning.text", "index": 0, "text": "a"}]);
    let deltas = [
        json!({"reasoning_details": entry}),
        json!({"content": "x"}),
        json!({"reasoning": "b"}),
        json!({"content": "y"}),
    ];

    // Act
    let upstream = reply(true, json!({}), &deltas, "stop");
    let (_, reply) = serve(&asked(Ingress::Anthropic, default_model, true, upstream)).await;

    // Assert
    assert_eq!(
        shown(Ingress::Anthropic, &reply, true).0,
        ["reasoning:a", "text:x", "reasoning:b", "text:y"]
    );
}

/// An entry that holds more than plain text reaches the client whole beside
/// the plain reasoning it repeats, on a stream that sent the plain text
/// first: the text may show twice, the entry is never cut.
#[tokio::test]
async fn an_entry_that_is_not_plain_text_is_never_cut() {
    let entry = |more: Value| {
        let mut entry = json!({"type": "reasoning.text", "id": "h1", "index": 0,
                               "format": "openai-responses-v1", "text": "r"});
        for (key, value) in more.as_object().expect("members") {
            entry[key] = value.clone();
        }
        entry
    };
    let twice = "reasoning:rr";
    let rows = [
        ("plain", entry(json!({})), vec!["reasoning:r"]),
        ("signed", entry(json!({"signature": "sig"})), vec![twice]),
        ("unknown member", entry(json!({"proof": "p"})), vec![twice]),
        (
            "summary",
            entry(json!({"type": "reasoning.summary"})),
            vec![twice],
        ),
        (
            "encrypted",
            json!({"type": "reasoning.encrypted", "id": "h1", "index": 0,
                   "format": "openai-responses-v1", "encrypted_content": "ENC", "data": "ENC"}),
            vec!["reasoning:r", "encrypted"],
        ),
    ];
    for client in TYPED {
        for (name, entry, reasoning) in &rows {
            // Act
            let deltas = [
                json!({"reasoning": "r"}),
                json!({"reasoning_details": [entry]}),
                json!({"content": "x"}),
            ];
            let upstream = reply(true, json!({}), &deltas, "stop");
            let (_, reply) = serve(&asked(client, default_model, true, upstream)).await;

            // Assert
            let mut expected = reasoning.clone();
            expected.push("text:x");
            let blocks = joined(shown(client, &reply, true).0);
            assert_eq!(blocks, expected, "{client:?} {name}");
        }
    }
}

/// A host's signature stays on the host's own text, whatever index the host
/// gives its entry: the lifted text beside it is a block of its own.
#[tokio::test]
async fn a_hosts_signature_never_lands_on_lifted_text() {
    let run_base = 1_u32 << 31;
    for index in [
        None,
        Some(0),
        Some(run_base),
        Some(run_base + 1),
        Some(u32::MAX),
    ] {
        for streamed in [false, true] {
            // Arrange
            let mut entry = json!({"type": "reasoning.text", "format": "anthropic-claude-v1",
                                   "text": "signed", "signature": "sig"});
            if let Some(index) = index {
                entry["index"] = json!(index);
            }
            let message = json!({"content": "x", "reasoning": "plain",
                                 "reasoning_details": [entry]});
            let deltas = [
                json!({"reasoning": "plain"}),
                json!({"reasoning_details": [entry]}),
                json!({"reasoning": " more"}),
                json!({"content": "x"}),
            ];

            // Act
            let upstream = reply(streamed, message, &deltas, "stop");
            let probe = asked(Ingress::Anthropic, default_model, streamed, upstream);
            let (_, reply) = serve(&probe).await;

            // Assert
            let (blocks, ..) = messages_reply(&reply, streamed);
            let signed: Vec<&Value> = blocks
                .iter()
                .filter(|block| block.get("signature").is_some_and(|sig| sig == "sig"))
                .collect();
            let name = format!("index={index:?} streamed={streamed}");
            assert_eq!(signed.len(), 1, "{name}: {blocks:?}");
            assert_eq!(signed[0]["thinking"], "signed", "{name}");
            let all = json!(blocks).to_string();
            assert!(all.contains("plain"), "{name}: {all}");
        }
    }
}

/// Details that repeat a part of the plain reasoning and then depart from it
/// were no repeat: the part left out so far is shown with the new text, also
/// when the entry that departs is signed and goes out whole.
#[tokio::test]
async fn details_that_depart_from_the_plain_reasoning_lose_nothing() {
    let entry = |text: &str| {
        json!({"type": "reasoning.text", "id": "h1", "index": 0,
               "format": "openai-responses-v1", "text": text})
    };
    let mut signed = entry(" next");
    signed["signature"] = json!("sig");
    for client in TYPED {
        for (name, departing) in [("plain", entry(" next")), ("signed", signed.clone())] {
            // Arrange
            let deltas = [
                json!({"reasoning": "The user"}),
                json!({"reasoning_details": [entry("The")]}),
                json!({"reasoning_details": [departing]}),
                json!({"content": "x"}),
            ];

            // Act
            let upstream = reply(true, json!({}), &deltas, "stop");
            let (_, reply) = serve(&asked(client, default_model, true, upstream)).await;

            // Assert
            assert_eq!(
                joined(shown(client, &reply, true).0),
                ["reasoning:The userThe next", "text:x"],
                "{client:?} {name}"
            );
        }
    }
}

/// Claude reasoning a host passes on beside the same plain text is shown
/// once. A Responses client gets a signed entry as an item of its own, unless
/// the reply holds a redacted one: then no Claude entry is shown there, and
/// the plain text is.
#[tokio::test]
async fn claude_entries_beside_the_same_plain_reasoning_are_shown_once() {
    let claude = |more: Value| {
        let mut entry = json!({"type": "reasoning.text", "index": 0,
                               "format": "anthropic-claude-v1"});
        for (key, value) in more.as_object().expect("members") {
            entry[key] = value.clone();
        }
        entry
    };
    let signed = claude(json!({"text": "one two", "signature": "sig"}));
    let redacted = json!({"type": "reasoning.encrypted", "index": 1,
                          "format": "anthropic-claude-v1", "data": "ENC"});
    let answer = || json!({"content": "x"});
    let chunk =
        |plain: &str, entries: Value| json!({"reasoning": plain, "reasoning_details": entries});
    let rows = [
        (
            "signed",
            json!([signed]),
            vec![chunk("one two", json!([signed])), answer()],
        ),
        (
            "signed before plain",
            json!([signed]),
            vec![
                json!({"reasoning_details": [signed]}),
                json!({"reasoning": "one two"}),
                answer(),
            ],
        ),
        (
            "redacted beside signed",
            json!([signed, redacted]),
            vec![chunk("one two", json!([signed, redacted])), answer()],
        ),
        (
            "redacted, then signed",
            json!([redacted, signed]),
            vec![
                json!({"reasoning_details": [redacted]}),
                chunk("one two", json!([signed])),
                answer(),
            ],
        ),
        (
            "signed, redacted, then plain",
            json!([signed, redacted]),
            vec![
                json!({"reasoning_details": [signed]}),
                json!({"reasoning_details": [redacted]}),
                json!({"reasoning": "one two"}),
                answer(),
            ],
        ),
        (
            "signed and plain, then redacted",
            json!([signed, redacted]),
            vec![
                chunk("one two", json!([signed])),
                json!({"reasoning_details": [redacted]}),
                answer(),
            ],
        ),
        (
            "both in every chunk, the signature at the end",
            json!([signed]),
            vec![
                chunk("one ", json!([claude(json!({"text": "one "}))])),
                chunk("two", json!([claude(json!({"text": "two"}))])),
                json!({"reasoning_details": [claude(json!({"signature": "sig"}))]}),
                answer(),
            ],
        ),
    ];
    for client in TYPED {
        for (name, entries, deltas) in &rows {
            for streamed in [false, true] {
                // Act
                let message = json!({"content": "x", "reasoning": "one two",
                                     "reasoning_details": entries});
                let upstream = reply(streamed, message, deltas, "stop");
                let (_, reply) = serve(&asked(client, default_model, streamed, upstream)).await;

                // Assert: an opaque block may stand beside the text.
                let mut blocks = shown(client, &reply, streamed).0;
                blocks.retain(|block| block != "encrypted");
                assert_eq!(
                    joined(blocks),
                    ["reasoning:one two", "text:x"],
                    "{client:?} {name} streamed={streamed}"
                );
            }
        }
    }
}

/// An entry of the host's between two parts of the plain reasoning ends the
/// block of the first: a Responses client gets three items, no two of them
/// under one id, on the stream and in the closing response.
#[tokio::test]
async fn a_hosts_entry_between_plain_reasoning_parts_it_into_two_items() {
    // Arrange
    let entry = json!({"type": "reasoning.text", "id": "h1", "index": 0,
                       "format": "openai-responses-v1", "text": "b"});
    let deltas = [
        json!({"reasoning": "a"}),
        json!({"reasoning_details": [entry]}),
        json!({"reasoning": "c"}),
        json!({"content": "x"}),
    ];

    // Act
    let upstream = reply(true, json!({}), &deltas, "stop");
    let probe = asked(Ingress::Responses, default_model, true, upstream);
    let (_, reply) = serve(&probe).await;

    // Assert
    let events = event_payloads(&reply);
    let of_type = |kind: &'static str| events.iter().filter(move |event| event["type"] == kind);
    let streamed: Vec<&Value> = of_type("response.output_item.done")
        .map(|event| &event["item"])
        .collect();
    let closing = of_type("response.completed").next().expect("completed");
    let closing: Vec<&Value> = closing["response"]["output"]
        .as_array()
        .expect("output")
        .iter()
        .collect();
    for (place, items) in [("stream", streamed), ("closing response", closing)] {
        let mut ids: Vec<&str> = items
            .iter()
            .filter(|item| item["type"] == "reasoning")
            .map(|item| item["id"].as_str().expect("id"))
            .collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), 3, "{place}: {items:?}");
    }
}
