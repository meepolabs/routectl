//! What each client receives of a Bedrock Converse reply whose text cites its
//! sources, whole and streamed, and what the next Converse request holds when
//! a Messages client sends that reply back. Every request runs through the
//! real `ingress_handle`. Upstreams are loopback mocks; no test leaves the
//! host.

use serde_json::{Value, json};
use wiremock::ResponseTemplate;

use super::reply_block_order_e2e_tests::Session;
use super::reply_content_e2e_tests::{
    chat_reply, messages_reply, received, request, responses_reply,
};
use super::stream_tool_identity_tests::converse_frame;
use super::zero_detection_tests::{BedrockShape, Case, Ingress, bedrock_case};

/// One block of the upstream reply, with its deltas in the order they stream.
#[derive(Clone)]
enum Block {
    Plain(&'static str),
    Cited(Vec<Value>),
    Call,
}

fn says(text: &str) -> Value {
    json!({"text": text})
}

fn cites(citation: &Value) -> Value {
    json!({"citation": citation})
}

fn members(deltas: &[Value], key: &str) -> Vec<Value> {
    deltas.iter().filter_map(|d| d.get(key).cloned()).collect()
}

fn whole_block(block: &Block) -> Value {
    match block {
        Block::Plain(text) => says(text),
        Block::Cited(deltas) => {
            let text: String = members(deltas, "text")
                .iter()
                .filter_map(Value::as_str)
                .collect();
            let content = if text.is_empty() {
                json!([])
            } else {
                json!([{"text": text}])
            };
            json!({"citationsContent": {
                "content": content, "citations": members(deltas, "citation")}})
        }
        Block::Call => json!({"toolUse": {
            "toolUseId": "call_a", "name": "look", "input": {"q": "x"}}}),
    }
}

fn block_frames(index: usize, block: &Block) -> Vec<(&'static str, Value)> {
    let deltas = match block {
        Block::Plain(text) => vec![says(text)],
        Block::Cited(deltas) => deltas.clone(),
        Block::Call => vec![json!({"toolUse": {"input": "{\"q\":\"x\"}"}})],
    };
    let mut frames = Vec::new();
    if matches!(block, Block::Call) {
        frames.push((
            "contentBlockStart",
            json!({"contentBlockIndex": index,
                   "start": {"toolUse": {"toolUseId": "call_a", "name": "look"}}}),
        ));
    }
    frames.extend(deltas.into_iter().map(|delta| {
        (
            "contentBlockDelta",
            json!({"contentBlockIndex": index, "delta": delta}),
        )
    }));
    frames.push(("contentBlockStop", json!({"contentBlockIndex": index})));
    frames
}

fn upstream(blocks: &[Block], streamed: bool) -> ResponseTemplate {
    let stop = if blocks.iter().any(|b| matches!(b, Block::Call)) {
        "tool_use"
    } else {
        "end_turn"
    };
    let usage = json!({"inputTokens": 3, "outputTokens": 9, "totalTokens": 12});
    if !streamed {
        let content: Vec<Value> = blocks.iter().map(whole_block).collect();
        return ResponseTemplate::new(200).set_body_json(json!({
            "output": {"message": {"role": "assistant", "content": content}},
            "stopReason": stop, "usage": usage}));
    }
    let mut frames = vec![("messageStart", json!({"role": "assistant"}))];
    for (index, block) in blocks.iter().enumerate() {
        frames.extend(block_frames(index, block));
    }
    frames.push(("messageStop", json!({"stopReason": stop})));
    frames.push((
        "metadata",
        json!({"usage": usage, "metrics": {"latencyMs": 1}}),
    ));
    let wire: Vec<u8> = frames
        .iter()
        .flat_map(|(kind, payload)| converse_frame(kind, payload))
        .collect();
    ResponseTemplate::new(200).set_body_raw(wire, "application/vnd.amazon.eventstream")
}

fn answering(client: Ingress, streamed: bool, blocks: &[Block]) -> Case {
    let mut probe = bedrock_case(
        "converse",
        BedrockShape::Converse,
        request(client, streamed),
        upstream(blocks, streamed),
    );
    probe.ingress = client;
    probe
}

fn found(source: &str) -> Value {
    json!({"title": "Hours", "source": source, "sourceContent": [{"text": "Open "}, {"text": "daily."}],
           "location": {"searchResultLocation": {"searchResultIndex": 1, "start": 2, "end": 4}}})
}

fn of_document() -> Value {
    json!({"title": "Notes", "sourceContent": [{"text": "Open daily."}],
           "location": {"documentChar": {"documentIndex": 0, "start": 4, "end": 15}}})
}

fn of_web() -> Value {
    json!({"title": "Hours", "location": {"web": {"url": "https://example.com/a",
                                                 "domain": "example.com"}}})
}

fn plain(text: &str) -> Value {
    json!({"type": "text", "text": text})
}

fn with_citations(text: &str, sources: &[&str]) -> Value {
    let citations: Vec<Value> = sources
        .iter()
        .map(|source| {
            json!({"type": "search_result_location", "cited_text": "Open daily.",
                   "search_result_index": 1, "source": source, "title": "Hours",
                   "start_block_index": 2, "end_block_index": 4})
        })
        .collect();
    json!({"type": "text", "text": text, "citations": citations})
}

struct Row {
    name: &'static str,
    upstream: Vec<Block>,
    messages: Vec<Value>,
}

fn rows() -> Vec<Row> {
    let call = json!({"type": "tool_use", "id": "call_a", "name": "look", "input": {"q": "x"}});
    let (a, b) = (found("doc-a"), found("doc-b"));
    vec![
        Row {
            name: "two text blocks and no citation",
            upstream: vec![Block::Plain("It is "), Block::Plain("open")],
            messages: vec![plain("It is "), plain("open")],
        },
        Row {
            name: "the whole answer is cited",
            upstream: vec![Block::Cited(vec![cites(&a), says("It is "), says("open")])],
            messages: vec![with_citations("It is open", &["doc-a"])],
        },
        Row {
            name: "between plain text, text of several bytes a character",
            upstream: vec![
                Block::Plain("\u{6771} is "),
                Block::Cited(vec![cites(&a), cites(&b), says("ouvert \u{e9}")]),
                Block::Plain("."),
            ],
            messages: vec![
                plain("\u{6771} is "),
                with_citations("ouvert \u{e9}", &["doc-a", "doc-b"]),
                plain("."),
            ],
        },
        Row {
            name: "cited between its text",
            upstream: vec![
                Block::Plain("It "),
                Block::Cited(vec![says("is "), cites(&a), says("open")]),
            ],
            messages: vec![plain("It "), with_citations("is open", &["doc-a"])],
        },
        Row {
            name: "cited after its text",
            upstream: vec![
                Block::Plain("It "),
                Block::Cited(vec![says("is open"), cites(&a)]),
                Block::Plain("."),
            ],
            messages: vec![
                plain("It "),
                with_citations("is open", &["doc-a"]),
                plain("."),
            ],
        },
        Row {
            name: "an empty text delta before the citation",
            upstream: vec![
                Block::Plain("It "),
                Block::Cited(vec![says(""), cites(&a), says("is open")]),
            ],
            messages: vec![plain("It "), with_citations("is open", &["doc-a"])],
        },
        Row {
            name: "a citation beside an empty text delta alone",
            upstream: vec![
                Block::Plain("It is open"),
                Block::Cited(vec![says(""), cites(&a)]),
                Block::Plain("."),
            ],
            messages: vec![plain("It is open"), plain(".")],
        },
        Row {
            name: "a citation with no text",
            upstream: vec![
                Block::Plain("It is open"),
                Block::Cited(vec![cites(&a)]),
                Block::Plain("."),
            ],
            messages: vec![plain("It is open"), plain(".")],
        },
        Row {
            name: "of a document",
            upstream: vec![
                Block::Plain("It is "),
                Block::Cited(vec![cites(&of_document()), says("open")]),
            ],
            messages: vec![
                plain("It is "),
                json!({"type": "text", "text": "open", "citations": [
                    {"type": "char_location", "cited_text": "Open daily.", "document_index": 0,
                     "document_title": "Notes", "file_id": null,
                     "start_char_index": 4, "end_char_index": 15}]}),
            ],
        },
        Row {
            name: "a kind a Messages client has no form for",
            upstream: vec![
                Block::Plain("It is "),
                Block::Cited(vec![cites(&of_web()), says("open")]),
            ],
            messages: vec![plain("It is "), plain("open")],
        },
        Row {
            name: "that kind with no text",
            upstream: vec![
                Block::Plain("It is open"),
                Block::Cited(vec![cites(&of_web())]),
                Block::Plain("."),
            ],
            messages: vec![plain("It is open"), plain(".")],
        },
        Row {
            name: "before a call",
            upstream: vec![
                Block::Plain("It is "),
                Block::Cited(vec![cites(&a), says("open")]),
                Block::Call,
            ],
            messages: vec![plain("It is "), with_citations("open", &["doc-a"]), call],
        },
    ]
}

fn text_of(blocks: &[Value]) -> String {
    blocks.iter().filter_map(|b| b["text"].as_str()).collect()
}

/// A Messages client gets every text block in its place, once, with the
/// citations it has a form for, whether it streams or not.
#[tokio::test]
async fn a_messages_client_gets_cited_text_in_place_with_its_citations() {
    for row in rows() {
        for streamed in [false, true] {
            // Act
            let probe = answering(Ingress::Anthropic, streamed, &row.upstream);
            let client = received(&probe).await;

            // Assert
            let (blocks, _, _) = messages_reply(&client, streamed);
            assert_eq!(blocks, row.messages, "{}, streamed={streamed}", row.name);
        }
    }
}

/// A Chat client gets the cited text inside its one string of content.
#[tokio::test]
async fn a_chat_client_gets_cited_text_inside_its_one_string() {
    for row in rows() {
        for streamed in [false, true] {
            // Act
            let probe = answering(Ingress::Chat, streamed, &row.upstream);
            let client = received(&probe).await;

            // Assert
            let context = format!("{}, streamed={streamed}", row.name);
            let reply = chat_reply(&client, streamed);
            assert_eq!(reply.content, text_of(&row.messages), "{context}");
            let calls = row.messages.iter().filter(|b| b["type"] == "tool_use");
            assert_eq!(reply.calls.len(), calls.count(), "{context}");
        }
    }
}

/// A Responses client gets the cited text as `output_text` of one message,
/// before any call.
#[tokio::test]
async fn a_responses_client_gets_cited_text_as_output_text() {
    for row in rows() {
        for streamed in [false, true] {
            // Act
            let probe = answering(Ingress::Responses, streamed, &row.upstream);
            let client = received(&probe).await;

            // Assert
            let context = format!("{}, streamed={streamed}", row.name);
            let (items, _, _) = responses_reply(&client, streamed);
            let parts = items[0]["content"].as_array().expect("content");
            assert!(
                parts.iter().all(|p| p["type"] == "output_text"),
                "{context}"
            );
            assert_eq!(text_of(parts), text_of(&row.messages), "{context}");
            let kinds: Vec<&str> = items.iter().filter_map(|i| i["type"].as_str()).collect();
            let calls = row.messages.iter().filter(|b| b["type"] == "tool_use");
            let expected = [&["message"][..], &["function_call"].repeat(calls.count())].concat();
            assert_eq!(kinds, expected, "{context}");
        }
    }
}

/// The cited reply a Messages client sends back reaches Converse as its text,
/// the same whether the reply was whole or streamed.
#[tokio::test]
async fn a_cited_reply_sent_back_reaches_converse_as_text() {
    let blocks = [
        Block::Plain("It is "),
        Block::Cited(vec![cites(&found("doc-a")), says("open")]),
        Block::Plain("."),
    ];
    for streamed in [false, true] {
        // Arrange
        let client = received(&answering(Ingress::Anthropic, streamed, &blocks)).await;
        let reply = messages_reply(&client, streamed).0;
        let session = Session::start().await;

        // Act
        let history = json!([{"role": "user", "content": "hi"},
                             {"role": "assistant", "content": reply},
                             {"role": "user", "content": "more"}]);
        session.reply("converse", history).await;

        // Assert
        let wire = session.upstream_body("converse").await;
        assert_eq!(
            wire["messages"][1],
            json!({"role": "assistant",
                   "content": [{"text": "It is "}, {"text": "open"}, {"text": "."}]}),
            "streamed={streamed}"
        );
    }
}
