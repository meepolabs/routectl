//! The text blocks, citations and server tool counts of a Messages upstream
//! reply, whole and streamed, as each client receives them, and what the next
//! upstream gets when a Messages or a Responses client sends the reply back.
//! Every request runs through the real `ingress_handle`. Upstreams are loopback
//! mocks; no test leaves the host.

use serde_json::{Value, json};

use super::reply_block_order_e2e_tests::Session;
use super::reply_content_e2e_tests::{
    PARIS, chat_whole, messages_body, messages_frames, messages_reply, received, request,
    responses_reply, tool_use_blocks,
};
use super::reply_lane_content_e2e_tests::MessagesLane;
use super::zero_detection_tests::{
    Case, Egress, Ingress, anthropic_complete, case, chat_complete, chat_provider,
    converse_complete, event_payloads, responses_stream,
};

fn plain(text: &str) -> Value {
    json!({"type": "text", "text": text})
}

fn with_citations(text: &str, citations: Value) -> Value {
    json!({"type": "text", "text": text, "citations": citations})
}

fn cited(text: &str) -> Value {
    let source = |index: &str| {
        json!({"type": "web_search_result_location", "cited_text": "caf\u{e9}",
               "url": "https://example.com/a", "title": "t", "encrypted_index": index})
    };
    with_citations(text, json!([source("Zmlyc3Q="), source("c2Vjb25k")]))
}

/// A web search the upstream ran, and its result.
fn search_blocks() -> [Value; 2] {
    [
        json!({"type": "server_tool_use", "id": "srvtoolu_1", "name": "web_search",
               "input": {"query": "q"}}),
        json!({"type": "web_search_tool_result", "tool_use_id": "srvtoolu_1", "content": [
            {"type": "web_search_result", "url": "https://example.com/a", "title": "t",
             "encrypted_content": "b3BhcXVl", "page_age": null}]}),
    ]
}

/// `client` asking `lane`, which answers `blocks` after two web searches.
fn searched(lane: MessagesLane, client: Ingress, streamed: bool, blocks: &[Value]) -> Case {
    let counts = json!({"web_search_requests": 2});
    let stop = ("end_turn", Value::Null);
    let mut whole = messages_body(blocks, stop.clone());
    whole["usage"]["server_tool_use"] = counts.clone();
    let mut frames = messages_frames(blocks, stop);
    let closing = frames
        .iter_mut()
        .find(|frame| frame["type"] == "message_delta")
        .expect("closing frame");
    closing["usage"]["server_tool_use"] = counts;
    lane.answering(client, streamed, &whole, &frames)
}

/// A Messages client gets the upstream's text blocks, each with the citations
/// it came with, and the server tool counts, whether it streams or not. An
/// empty text block with no citations holds nothing and is left out.
#[tokio::test]
async fn whole_and_streamed_replies_carry_the_same_text_blocks_citations_and_tool_counts() {
    let [paris, _] = tool_use_blocks();
    let [search, found] = search_blocks();
    let same = |blocks: Vec<Value>| (blocks.clone(), blocks);
    // (row, (upstream blocks, client blocks))
    let rows = [
        ("one cited block", same(vec![cited("a")])),
        (
            "some cited",
            same(vec![plain("a "), cited("b"), plain(".")]),
        ),
        ("none cited", same(vec![plain("a "), plain("b")])),
        (
            "null citations",
            same(vec![with_citations("a", Value::Null)]),
        ),
        (
            "empty citations",
            same(vec![with_citations("a", json!([]))]),
        ),
        (
            "beside a call",
            same(vec![plain("a "), cited("b"), paris.clone()]),
        ),
        (
            "after a search",
            same(vec![search, found, plain("a "), cited("b")]),
        ),
        (
            "an empty plain block",
            (
                vec![plain(""), plain("a "), cited("b")],
                vec![plain("a "), cited("b")],
            ),
        ),
        (
            "an empty plain block beside a call",
            (vec![plain(""), paris.clone()], vec![paris.clone()]),
        ),
        ("an empty cited block", same(vec![plain("a "), cited("")])),
    ];
    for lane in MessagesLane::ALL {
        for (row, (upstream, expected)) in &rows {
            for streamed in [false, true] {
                // Arrange
                let probe = searched(lane, Ingress::Anthropic, streamed, upstream);

                // Act
                let body = received(&probe).await;

                // Assert
                let (blocks, _, usage) = messages_reply(&body, streamed);
                let context = format!("{row}, {lane:?}, streamed={streamed}");
                assert_eq!(&blocks, expected, "{context}");
                assert_eq!(
                    usage["server_tool_use"],
                    json!({"web_search_requests": 2}),
                    "{context}"
                );
            }
        }
    }
}

/// A Chat client gets one string and a Responses client one text part for a
/// text answer, however the upstream split it. Beside a call, a Responses
/// client gets one part per block, unless a block is cited. Only a Responses
/// client of Claude's own API gets the citations.
#[tokio::test]
async fn chat_and_responses_clients_get_the_text_of_split_and_cited_answers() {
    let [paris, _] = tool_use_blocks();
    // (row, upstream blocks, the texts a Responses client gets)
    let rows = [
        ("one cited block", vec![cited("ab")], vec!["ab"]),
        ("none cited", vec![plain("a"), plain("b")], vec!["ab"]),
        ("some cited", vec![plain("a"), cited("b")], vec!["ab"]),
        (
            "null and empty citations",
            vec![
                with_citations("a", Value::Null),
                with_citations("b", json!([])),
            ],
            vec!["ab"],
        ),
        (
            "beside a call",
            vec![plain("a"), cited("b"), paris.clone()],
            vec!["a", "b"],
        ),
    ];
    for lane in MessagesLane::ALL {
        for (row, blocks, texts) in &rows {
            // Arrange
            let calls = blocks.contains(&paris);
            let mut message = json!({"role": "assistant", "content": "ab"});
            let cites = blocks.contains(&cited("b")) || blocks.contains(&cited("ab"));
            let parts: Vec<Value> = if cites && matches!(lane, MessagesLane::AnthropicApi) {
                let start = usize::from(!blocks.contains(&cited("ab")));
                vec![json!({"type": "output_text", "text": "ab",
                            "annotations": [url_citation("t", start, 2)]})]
            } else {
                let part =
                    |text: &&str| json!({"type": "output_text", "text": text, "annotations": []});
                texts.iter().map(part).collect()
            };
            let mut items = vec![json!({"type": "message", "role": "assistant",
                                        "status": "completed", "content": parts})];
            if calls {
                message["tool_calls"] = json!([{"id": "call_a", "type": "function",
                    "function": {"name": "weather", "arguments": PARIS}}]);
                items.push(json!({"type": "function_call", "call_id": "call_a",
                                  "name": "weather", "arguments": PARIS}));
            }

            // Act
            let to_chat = received(&searched(lane, Ingress::Chat, false, blocks)).await;
            let to_responses = received(&searched(lane, Ingress::Responses, false, blocks)).await;

            // Assert
            let chat: Value = serde_json::from_slice(&to_chat).expect("completion");
            assert_eq!(chat["choices"][0]["message"], message, "{row}, {lane:?}");
            let (output, _, _) = responses_reply(&to_responses, false);
            assert_eq!(output, items, "{row}, {lane:?}");
        }
    }
}

fn url_citation(title: &str, start: usize, end: usize) -> Value {
    json!({"type": "url_citation", "url": PAGE, "title": title,
           "start_index": start, "end_index": end})
}

const PAGE: &str = "https://example.com/a";

/// A Responses client of Claude's own API reads each page Claude cites on the
/// text it stands on, counted in characters within the part that holds it,
/// after a search or without one. Nothing else of a citation is sent.
#[tokio::test]
async fn a_responses_client_gets_each_cited_page_on_the_text_it_supports() {
    let [search, found] = search_blocks();
    let [paris, _] = tool_use_blocks();
    let untitled = with_citations(
        "b",
        json!([{"type": "web_search_result_location", "cited_text": "c", "url": PAGE,
                "title": null, "encrypted_index": "e"}]),
    );
    let of_document = with_citations(
        "a",
        json!([{"type": "char_location", "cited_text": "c", "document_index": 0,
                "document_title": "d", "start_char_index": 0, "end_char_index": 1}]),
    );
    let thought = json!({"type": "thinking", "thinking": "hm", "signature": "sig"});
    // (row, upstream blocks, (text, annotations) of each message item)
    let rows = vec![
        (
            "after a search, past text of several bytes a character",
            vec![
                search.clone(),
                found.clone(),
                plain("\u{1f600}\u{e9} "),
                cited("\u{6771}\u{4eac}"),
                plain("."),
            ],
            vec![(
                "\u{1f600}\u{e9} \u{6771}\u{4eac}.",
                vec![url_citation("t", 3, 5)],
            )],
        ),
        (
            "no search",
            vec![cited("ab")],
            vec![("ab", vec![url_citation("t", 0, 2)])],
        ),
        (
            "one page on two blocks",
            vec![cited("ab"), plain(" "), cited("c")],
            vec![(
                "ab c",
                vec![url_citation("t", 0, 2), url_citation("t", 3, 4)],
            )],
        ),
        (
            "before and after a search",
            vec![plain("a"), cited("b"), search, found, cited("cd")],
            vec![
                ("ab", vec![url_citation("t", 1, 2)]),
                ("cd", vec![url_citation("t", 0, 2)]),
            ],
        ),
        (
            "a page without a title",
            vec![plain("a"), untitled],
            vec![("ab", vec![url_citation(PAGE, 1, 2)])],
        ),
        (
            "another kind of citation",
            vec![of_document, cited("b")],
            vec![("ab", vec![url_citation("t", 1, 2)])],
        ),
        (
            "beside thinking and a call",
            vec![thought, plain("a"), cited("b"), paris],
            vec![("ab", vec![url_citation("t", 1, 2)])],
        ),
    ];
    for (row, blocks, expected) in &rows {
        for streamed in [false, true] {
            // Arrange
            let lane = MessagesLane::AnthropicApi;
            let probe = searched(lane, Ingress::Responses, streamed, blocks);

            // Act
            let client = received(&probe).await;

            // Assert
            let context = format!("{row}, streamed={streamed}");
            let expected: Vec<Value> = expected
                .iter()
                .map(|(text, cited)| {
                    json!([{"type": "output_text", "text": text, "annotations": cited}])
                })
                .collect();
            let (items, _, _) = responses_reply(&client, streamed);
            let messages = items.iter().filter(|item| item["type"] == "message");
            let contents: Vec<Value> = messages.map(|item| item["content"].clone()).collect();
            assert_eq!(contents, expected, "{context}");
            let bytes = String::from_utf8_lossy(&client);
            for hidden in ["cited_text", "encrypted_index", "Zmlyc3Q=", "char_location"] {
                assert!(!bytes.contains(hidden), "{context}: {hidden}");
            }
            if streamed {
                assert_annotations_streamed(&event_payloads(&client), &expected, &context);
            }
        }
    }
}

/// Each annotation of `contents`, the content of each message item in order,
/// has one event of its own, sent when exactly the text up to its end has
/// streamed, and stands in the event that closes its part.
fn assert_annotations_streamed(events: &[Value], contents: &[Value], context: &str) {
    let mut texts: Vec<(Value, String)> = Vec::new();
    let mut added: Vec<Vec<Value>> = Vec::new();
    let mut closed = Vec::new();
    for event in events {
        match event["type"].as_str().unwrap_or_default() {
            "response.content_part.added" => {
                texts.push((event["output_index"].clone(), String::new()));
                added.push(Vec::new());
            }
            "response.output_text.delta" => {
                let more = event["delta"].as_str().expect("delta");
                texts.last_mut().expect("an open part").1.push_str(more);
            }
            "response.output_text.annotation.added" => {
                let (output_index, text) = texts.last().expect("an open part");
                let seen = added.last_mut().expect("an open part");
                assert_eq!(event["output_index"], *output_index, "{context}");
                assert_eq!(event["content_index"], 0, "{context}");
                assert_eq!(event["annotation_index"], seen.len(), "{context}");
                assert_eq!(
                    event["annotation"]["end_index"],
                    text.chars().count(),
                    "{context}: sent as its block ended"
                );
                seen.push(event["annotation"].clone());
            }
            "response.content_part.done" => closed.push(json!([event["part"]])),
            _ => {}
        }
    }
    let listed: Vec<Value> = contents
        .iter()
        .map(|c| c[0]["annotations"].clone())
        .collect();
    assert_eq!(json!(added), json!(listed), "{context}");
    assert_eq!(closed, contents, "{context}");
}

/// What a Claude-format reply brings in OpenAI's own form was not made here: a
/// citation of that type reaches no Responses client, and an item of that type
/// does not change how the text around it is shown.
#[tokio::test]
async fn openai_forms_a_claude_format_reply_brings_itself_are_not_taken_for_ours() {
    let own = with_citations(
        "a",
        json!([{"type": "url_citation", "url": PAGE, "title": "t", "start_index": 0,
                "end_index": 1, "cited_text": "CITED", "encrypted_index": "INDEX",
                "extra": {"x": 1}}]),
    );
    let item = json!({"type": "web_search_call", "id": "ws_1", "status": "completed"});
    let part = |text: &str| json!({"type": "output_text", "text": text, "annotations": []});
    let message = |parts: Vec<Value>| json!({"type": "message", "role": "assistant", "status": "completed", "content": parts});
    for lane in ["invoke", "mantle", "direct"] {
        for streamed in [false, true] {
            // Arrange
            let probe = |blocks: &[Value]| {
                let messages = if lane == "invoke" {
                    MessagesLane::BedrockInvoke
                } else {
                    MessagesLane::AnthropicApi
                };
                let mut probe = searched(messages, Ingress::Responses, streamed, blocks);
                if lane == "mantle" {
                    probe.egress = Egress::AnthropicMantle;
                }
                probe
            };

            // Act
            let cited = received(&probe(&[own.clone(), plain("b")])).await;
            let around = received(&probe(&[plain("a"), item.clone(), plain("b")])).await;

            // Assert
            let context = format!("{lane}, streamed={streamed}");
            let (items, _, _) = responses_reply(&cited, streamed);
            assert_eq!(items, [message(vec![part("ab")])], "{context}");
            let bytes = String::from_utf8_lossy(&cited);
            for hidden in ["CITED", "INDEX", "extra", PAGE] {
                assert!(!bytes.contains(hidden), "{context}: {hidden}");
            }
            let (items, _, _) = responses_reply(&around, streamed);
            let expected = if streamed {
                vec![message(vec![part("ab")])]
            } else {
                let mut shown = item.clone();
                shown.as_object_mut().expect("item").remove("id");
                vec![message(vec![part("a"), part("b")]), shown]
            };
            assert_eq!(items, expected, "{context}");
        }
    }
}

/// Codex keeps a reply's annotations and sends them back. OpenAI gets them as
/// Codex wrote them; every other upstream gets the text without them.
#[tokio::test]
async fn a_cited_reply_sent_back_by_a_responses_client_keeps_its_citations_for_openai_alone() {
    let gemini = wiremock::ResponseTemplate::new(200).set_body_json(json!({
        "candidates": [{"content": {"role": "model", "parts": [{"text": "ok"}]},
                        "finishReason": "STOP", "index": 0}],
        "usageMetadata": {"promptTokenCount": 3, "candidatesTokenCount": 1,
                          "totalTokenCount": 4}}));
    let blocks = [plain("It is "), cited("open")];
    for streamed in [false, true] {
        // Arrange
        let lane = MessagesLane::AnthropicApi;
        let client = received(&searched(lane, Ingress::Responses, streamed, &blocks)).await;
        let sent = responses_reply(&client, streamed).0.remove(0);
        assert_eq!(
            sent["content"][0]["annotations"],
            json!([url_citation("t", 6, 10)])
        );
        let user = |text: &str| json!({"type": "message", "role": "user", "content": text});
        let input = json!([user("first"), sent, user("more")]);
        let session = Session::with([
            ("responses", responses_stream()),
            ("anthropic-api", anthropic_complete()),
            ("anthropic-api-mantle", anthropic_complete()),
            ("invoke", anthropic_complete()),
            ("converse", converse_complete()),
            ("chat", chat_complete()),
            ("gemini", gemini.clone()),
        ])
        .await;

        // Act
        session
            .responses_client_bytes("responses", &input, false)
            .await;

        // Assert
        let body = session.upstream_body("responses").await;
        assert_eq!(
            body["input"][1]["content"], sent["content"],
            "streamed={streamed}"
        );
        for target in [
            "anthropic-api",
            "anthropic-api-mantle",
            "invoke",
            "converse",
            "chat",
            "gemini",
        ] {
            // Act
            session.responses_client_bytes(target, &input, false).await;

            // Assert
            let wire = session.upstream_body(target).await.to_string();
            assert!(wire.contains("It is open"), "{target}: {wire}");
            for trace in ["annotations", "url_citation", "citations", PAGE] {
                assert!(!wire.contains(trace), "{target}: {trace} in {wire}");
            }
        }
    }
}

/// Text parts a Chat upstream sent apart stay apart for a Responses client.
#[tokio::test]
async fn a_responses_client_keeps_the_text_parts_of_a_chat_upstream_apart() {
    // Arrange
    let probe = case(
        "chat upstream, two text parts",
        Ingress::Responses,
        request(Ingress::Responses, false),
        chat_whole(
            json!({"role": "assistant", "content": [plain("a"), plain("b")]}),
            "stop",
        ),
        chat_provider,
    );

    // Act
    let body = received(&probe).await;

    // Assert
    assert_eq!(
        responses_reply(&body, false).0[0]["content"],
        json!([{"type": "output_text", "text": "a", "annotations": []},
               {"type": "output_text", "text": "b", "annotations": []}])
    );
}

/// A Messages client that sends a cited reply back gives the next upstream
/// the same assistant turn whether the reply was whole or streamed: every
/// block in place, no empty text, and citations only as a list.
#[tokio::test]
async fn an_echoed_cited_reply_reaches_the_next_upstream_the_same_whole_or_streamed() {
    let [search, found] = search_blocks();
    let turn = |last: Value| {
        vec![
            plain("a "),
            plain("b "),
            cited("c "),
            with_citations("d ", json!([])),
            last,
        ]
    };
    let upstream = turn(with_citations("e", Value::Null));
    let expected = turn(plain("e"));
    let searches = [&[][..], &[search, found]];
    for (lane, target) in MessagesLane::ALL
        .into_iter()
        .zip(["anthropic-api", "invoke"])
    {
        for (before, streamed) in searches.into_iter().flat_map(|s| [(s, false), (s, true)]) {
            // Arrange
            let blocks = [before, &upstream].concat();
            let probe = searched(lane, Ingress::Anthropic, streamed, &blocks);
            let reply = messages_reply(&received(&probe).await, streamed).0;
            let session = Session::start().await;

            // Act
            let history = json!([{"role": "user", "content": "hi"},
                                 {"role": "assistant", "content": reply},
                                 {"role": "user", "content": "more"}]);
            session.reply(target, history).await;

            // Assert
            let wire = session.upstream_body(target).await;
            let turn = [before, &expected].concat();
            assert_eq!(
                wire["messages"][1],
                json!({"role": "assistant", "content": turn}),
                "{target}, streamed={streamed}, searches={}",
                before.len()
            );
        }
    }
}
