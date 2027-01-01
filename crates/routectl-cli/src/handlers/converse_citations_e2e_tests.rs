//! What each client receives of a Bedrock Converse reply whose text cites its
//! sources, whole and streamed, and what the next Converse request holds when
//! a Messages client sends that reply back. Every request runs through the
//! real `ingress_handle`. Upstreams are loopback mocks; no test leaves the
//! host.

use serde_json::{Value, json};
use wiremock::ResponseTemplate;

use super::chat_search_e2e_tests::gemini_complete;
use super::reply_block_order_e2e_tests::Session;
use super::reply_content_e2e_tests::{
    chat_reply, chat_whole, messages_body, messages_frames, messages_reply, named_sse, received,
    request, responses_reply,
};
use super::stream_tool_identity_tests::converse_frame;
use super::zero_detection_tests::{
    BedrockShape, Case, Ingress, anthropic_complete, anthropic_provider, bedrock_case, case,
    responses_stream,
};

/// One block of the upstream reply, with its deltas in the order they stream.
#[derive(Clone)]
enum Block {
    Plain(&'static str),
    Cited(Vec<Value>),
    Call,
    /// Reasoning of this text, signed `sig`.
    Reasoned(&'static str),
    Redacted,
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
        Block::Reasoned(text) => json!({"reasoningContent": {
            "reasoningText": {"text": text, "signature": "sig"}}}),
        Block::Redacted => json!({"reasoningContent": {"redactedContent": "AAECAwQF"}}),
    }
}

fn block_frames(index: usize, block: &Block) -> Vec<(&'static str, Value)> {
    let deltas = match block {
        Block::Plain(text) => vec![says(text)],
        Block::Cited(deltas) => deltas.clone(),
        Block::Call => vec![json!({"toolUse": {"input": "{\"q\":\"x\"}"}})],
        Block::Reasoned(text) => vec![
            json!({"reasoningContent": {"text": text}}),
            json!({"reasoningContent": {"signature": "sig"}}),
        ],
        Block::Redacted => vec![json!({"reasoningContent": {"redactedContent": "AAECAwQF"}})],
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

/// Cited text on either side of reasoning, signed and redacted.
fn rows_beside_reasoning() -> Vec<Row> {
    let cited = |text: &str| Block::Cited(vec![cites(&found("doc-a")), says(text)]);
    let of_cited = |text: &str| with_citations(text, &["doc-a"]);
    let thinking = |text: &str| json!({"type": "thinking", "thinking": text, "signature": "sig"});
    let redacted = || json!({"type": "redacted_thinking", "data": "AAECAwQF"});
    vec![
        Row {
            name: "after signed reasoning",
            upstream: vec![Block::Reasoned("why"), cited("open")],
            messages: vec![thinking("why"), of_cited("open")],
        },
        Row {
            name: "before signed reasoning",
            upstream: vec![cited("open"), Block::Reasoned("why")],
            messages: vec![of_cited("open"), thinking("why")],
        },
        Row {
            name: "after redacted reasoning",
            upstream: vec![Block::Redacted, cited("open")],
            messages: vec![redacted(), of_cited("open")],
        },
        Row {
            name: "before redacted reasoning",
            upstream: vec![cited("open"), Block::Redacted],
            messages: vec![of_cited("open"), redacted()],
        },
        Row {
            name: "around signed and redacted reasoning",
            upstream: vec![
                Block::Reasoned("why"),
                cited("It is "),
                Block::Redacted,
                Block::Reasoned("and"),
                cited("open"),
            ],
            messages: vec![
                thinking("why"),
                of_cited("It is "),
                redacted(),
                thinking("and"),
                of_cited("open"),
            ],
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

/// Beside reasoning, a stream keeps the order of the upstream, and a whole reply
/// holds the same blocks with the reasoning first.
#[tokio::test]
async fn a_messages_client_gets_cited_text_beside_reasoning() {
    for row in rows_beside_reasoning() {
        for streamed in [false, true] {
            // Act
            let probe = answering(Ingress::Anthropic, streamed, &row.upstream);
            let client = received(&probe).await;

            // Assert
            let mut expected = row.messages.clone();
            if !streamed {
                // The whole-reply render puts all reasoning before the content.
                expected.sort_by_key(|block| block["type"] == "text");
            }
            let (blocks, _, _) = messages_reply(&client, streamed);
            assert_eq!(blocks, expected, "{}, streamed={streamed}", row.name);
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

/// A cited reply of Converse or of Claude that a Messages client sends on to
/// another provider: a Claude target gets each text block with its citations as
/// the client held them, every other target the text alone, in order.
#[tokio::test]
async fn a_cited_reply_sent_on_reaches_another_provider_in_place() {
    let client = Ingress::Anthropic;
    let cited = [
        plain("It is "),
        with_citations("open", &["doc-a", "doc-b"]),
        plain(" and "),
        with_citations("free", &["doc-a"]),
    ];
    let bare = ["It is ", "open", " and ", "free"];
    let of_converse = [
        Block::Plain("It is "),
        Block::Cited(vec![
            cites(&found("doc-a")),
            cites(&found("doc-b")),
            says("open"),
        ]),
        Block::Plain(" and "),
        Block::Cited(vec![cites(&found("doc-a")), says("free")]),
    ];
    let of_claude = |streamed: bool| {
        let stop = ("end_turn", Value::Null);
        let upstream = if streamed {
            named_sse(&messages_frames(&cited, stop))
        } else {
            ResponseTemplate::new(200).set_body_json(messages_body(&cited, stop))
        };
        let body = request(client, streamed);
        case("claude", client, body, upstream, anthropic_provider)
    };
    let ok = json!({"role": "assistant", "content": "ok"});
    let targets = [
        ("anthropic-api", anthropic_complete()),
        ("chat", chat_whole(ok, "stop")),
        ("responses", responses_stream()),
        ("gemini", gemini_complete()),
    ];
    for streamed in [false, true] {
        let sources = [
            ("converse", answering(client, streamed, &of_converse)),
            ("claude", of_claude(streamed)),
        ];
        for (source, probe) in sources {
            // Arrange
            let reply = messages_reply(&received(&probe).await, streamed).0;
            assert_eq!(reply, cited, "{source}, streamed={streamed}");
            let history = json!([{"role": "user", "content": "hi"},
                                 {"role": "assistant", "content": reply},
                                 {"role": "user", "content": "more"}]);
            for (target, served) in &targets {
                // Act
                let session = Session::with([(*target, served.clone())]).await;
                session.client_bytes(target, history.clone(), false).await;

                // Assert
                let sent = session.upstream_body(target).await;
                let row = format!("{source} -> {target}, streamed={streamed}");
                let turn = ["messages", "input", "contents"]
                    .into_iter()
                    .find_map(|key| sent.get(key))
                    .map(|turns| turns[1].clone())
                    .expect("turns");
                let expected = match *target {
                    "anthropic-api" => json!({"role": "assistant", "content": cited}),
                    "chat" => json!({"role": "assistant", "content": bare.map(plain)}),
                    "gemini" => json!({"role": "model",
                                       "parts": bare.map(|text| json!({"text": text}))}),
                    _ => json!({"type": "message", "role": "assistant", "content":
                        bare.map(|text| json!({"type": "output_text", "text": text}))}),
                };
                assert_eq!(turn, expected, "{row}");
            }
        }
    }
}

/// A Messages client's search result that asks for citations, named by `source`.
fn offered(source: &str) -> Value {
    json!({"type": "search_result", "source": source, "title": "Hours",
           "citations": {"enabled": true}, "content": [
               {"type": "text", "text": "Closed on Monday."},
               {"type": "text", "text": "Open daily."}]})
}

/// Every object under `value`, in order, that `is_one` holds for.
fn found_in<'a>(value: &'a Value, is_one: &dyn Fn(&Value) -> bool, out: &mut Vec<&'a Value>) {
    if is_one(value) {
        out.push(value);
    }
    match value {
        Value::Array(items) => items.iter().for_each(|v| found_in(v, is_one, out)),
        Value::Object(map) => map.values().for_each(|v| found_in(v, is_one, out)),
        _ => {}
    }
}

fn position_of(source: &str, offered: &[&Value]) -> Option<usize> {
    offered.iter().position(|block| block["source"] == source)
}

/// A citation Converse gives by the search results it was sent names the same
/// one in the client's own request, in messages and tool results alike. One in a
/// tool result that also holds other parts is sent as data, so the ones after it
/// count one less than in the client's request.
#[tokio::test]
async fn a_cited_search_result_is_the_clients_own_unless_one_before_it_went_as_data() {
    let call = |id: &str| {
        json!({"role": "assistant", "content": [
            {"type": "tool_use", "id": id, "name": "weather", "input": {}}]})
    };
    let answer = |id: &str, content: Value| {
        json!({"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": id, "content": content}]})
    };
    let history = |second: Value| {
        json!([
            {"role": "user", "content": [offered("m-0"), offered("m-1"),
                                         {"type": "text", "text": "when?"}]},
            call("t1"),
            answer("t1", second),
            call("t2"),
            answer("t2", json!([offered("t2-0")])),
        ])
    };
    let rows = [
        (
            "all sent as search results",
            history(json!([offered("t1-0"), offered("t1-1")])),
            0,
        ),
        (
            "one beside a text",
            history(json!([offered("t1-0"), plain("and")])),
            1,
        ),
    ];
    for (name, messages, behind) in rows {
        let mut client_blocks = Vec::new();
        found_in(
            &messages,
            &|v| v["type"] == "search_result",
            &mut client_blocks,
        );
        for streamed in [false, true] {
            for source in ["m-0", "m-1", "t2-0"] {
                // Arrange: the place of the source in what Converse is sent.
                let session =
                    Session::with([("converse", upstream(&[Block::Plain("ok")], streamed))]).await;
                session
                    .client_bytes("converse", messages.clone(), streamed)
                    .await;
                let sent = session.upstream_body("converse").await;
                let mut sent_blocks = Vec::new();
                found_in(
                    &sent,
                    &|v| v.get("searchResult").is_some(),
                    &mut sent_blocks,
                );
                let sent_blocks: Vec<&Value> =
                    sent_blocks.iter().map(|v| &v["searchResult"]).collect();
                let at = position_of(source, &sent_blocks).expect("sent");
                assert_eq!(sent_blocks[at]["content"][1]["text"], "Open daily.");
                let citation = json!({"title": "Hours", "source": source,
                    "sourceContent": [{"text": "Open daily."}],
                    "location": {"searchResultLocation": {
                        "searchResultIndex": at, "start": 1, "end": 2}}});
                let reply = [Block::Cited(vec![cites(&citation), says("open")])];

                // Act
                let session = Session::with([("converse", upstream(&reply, streamed))]).await;
                let bytes = session
                    .client_bytes("converse", messages.clone(), streamed)
                    .await;

                // Assert
                let row = format!("{name}, {source}, streamed={streamed}");
                let (blocks, _, _) = messages_reply(&bytes, streamed);
                let cited = &blocks[0]["citations"][0];
                let own = position_of(source, &client_blocks).expect("offered");
                let expected = own - if source == "t2-0" { behind } else { 0 };
                assert_eq!(cited["search_result_index"], expected, "{row}");
                assert_eq!(cited["source"], source, "{row}");
                let (start, end) = (&cited["start_block_index"], &cited["end_block_index"]);
                assert_eq!((start, end), (&json!(1), &json!(2)), "{row}");
            }
        }
    }
}
