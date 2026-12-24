//! The text blocks, citations and server tool counts of a Messages upstream
//! reply, whole and streamed, as each client receives them, and what the next
//! upstream gets when a Messages client sends the reply back. Every request
//! runs through the real `ingress_handle`. Upstreams are loopback mocks; no
//! test leaves the host.

use serde_json::{Value, json};

use super::reply_block_order_e2e_tests::Session;
use super::reply_content_e2e_tests::{
    PARIS, chat_whole, messages_body, messages_frames, messages_reply, received, request,
    responses_reply, tool_use_blocks,
};
use super::reply_lane_content_e2e_tests::MessagesLane;
use super::zero_detection_tests::{Case, Ingress, case, chat_provider};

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
/// text answer, with no citations, however the upstream split it. Beside a
/// call, a Responses client gets one part per block.
#[tokio::test]
async fn chat_and_responses_clients_get_plain_text_for_split_and_cited_answers() {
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
            let parts: Vec<Value> = texts
                .iter()
                .map(|text| json!({"type": "output_text", "text": text, "annotations": []}))
                .collect();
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
