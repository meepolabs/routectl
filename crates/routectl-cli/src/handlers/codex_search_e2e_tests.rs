//! A Responses client's hosted web search served by a direct Claude target:
//! the body the upstream receives, the items and usage the reply becomes,
//! whole and streamed, what the reply teaches about the target, and what each
//! upstream gets when the client sends that reply back as history. Every
//! request runs through the real `ingress_handle`. Upstreams are loopback
//! mocks; no test leaves the host.

use routectl_core::capability::Verdict;
use serde_json::{Value, json};
use wiremock::ResponseTemplate;

use super::converted_search_e2e_tests::{claude_searches, learned_about_search};
use super::reply_block_order_e2e_tests::Session;
use super::reply_content_e2e_tests::{
    messages_body, messages_frames, named_sse, received, responses_reply,
};
use super::reply_lane_content_e2e_tests::MessagesLane;
use super::zero_detection_tests::{
    ALIAS, Case, Egress, Ingress, UPSTREAM, anthropic_complete, anthropic_provider, case,
    event_payloads, responses_provider, responses_stream, serve_recording,
};

pub(super) const PAGE: &str = "https://example.com/caf\u{e9}";
const OTHER_PAGE: &str = "https://example.org/b";
const QUERY: &str = "caf\u{e9} \u{6771}\u{4eac} hours";
const OWN_ID: &str = "ws_routectl_";
/// In every encrypted member of a Claude reply here.
const ENCRYPTED: &str = "ENCRYPTED-COPY";

// ---------------------------------------------------------------------------
// Upstream replies
// ---------------------------------------------------------------------------

pub(super) fn text(text: &str) -> Value {
    json!({"type": "text", "text": text})
}

pub(super) fn used(id: &str, query: &str) -> Value {
    json!({"type": "server_tool_use", "id": id, "name": "web_search", "input": {"query": query}})
}

fn result(id: &str, content: Value) -> Value {
    json!({"type": "web_search_tool_result", "tool_use_id": id, "content": content})
}

pub(super) fn found(id: &str, urls: &[&str]) -> Value {
    let pages = urls.iter().map(|url| {
        json!({"type": "web_search_result", "url": url, "title": "t", "page_age": null,
               "encrypted_content": ENCRYPTED})
    });
    result(id, pages.collect())
}

pub(super) fn failed(id: &str) -> Value {
    let error = json!({"type": "web_search_tool_result_error", "error_code": "unavailable"});
    result(id, error)
}

/// The stream frames of `blocks`, each search's input split over two deltas,
/// as Claude sends it.
pub(super) fn frames(blocks: &[Value], stop: &str) -> Vec<Value> {
    let mut out = Vec::new();
    for mut frame in messages_frames(blocks, (stop, Value::Null)) {
        let block = &mut frame["content_block"];
        if block["type"] != "server_tool_use" {
            out.push(frame);
            continue;
        }
        let input = std::mem::replace(&mut block["input"], json!({})).to_string();
        let index = frame["index"].clone();
        out.push(frame);
        let (head, tail) = input.split_at(input.floor_char_boundary(input.len() / 2));
        for part in ["", head, tail] {
            out.push(json!({"type": "content_block_delta", "index": index,
                "delta": {"type": "input_json_delta", "partial_json": part}}));
        }
    }
    out
}

pub(super) fn upstream(blocks: &[Value], stop: &str, streamed: bool) -> ResponseTemplate {
    let usage = json!({"server_tool_use": {"web_search_requests": 1}});
    upstream_with(blocks, stop, &usage, streamed)
}

/// As [`upstream`], with the members of `usage` on the reply's usage.
pub(super) fn upstream_with(
    blocks: &[Value],
    stop: &str,
    usage: &Value,
    streamed: bool,
) -> ResponseTemplate {
    let add_to = |own: &mut Value| {
        for (key, value) in usage.as_object().expect("usage members") {
            own[key] = value.clone();
        }
    };
    if !streamed {
        let mut body = messages_body(blocks, (stop, Value::Null));
        add_to(&mut body["usage"]);
        return ResponseTemplate::new(200).set_body_json(body);
    }
    let mut frames = frames(blocks, stop);
    let end = frames.iter_mut().find(|f| f["type"] == "message_delta");
    add_to(&mut end.expect("message_delta")["usage"]);
    named_sse(&frames)
}

// ---------------------------------------------------------------------------
// The client
// ---------------------------------------------------------------------------

/// The turn Codex sends: a function tool and its hosted search.
fn codex_turn(search: Value, streamed: bool) -> Value {
    json!({"model": ALIAS, "stream": streamed, "input": "hi", "tool_choice": "auto",
        "tools": [{"type": "function", "name": "shell", "parameters": {"type": "object"}}, search]})
}

pub(super) fn searching(streamed: bool, upstream: ResponseTemplate) -> Case {
    let search = json!({"type": "web_search", "external_web_access": true});
    let body = codex_turn(search, streamed);
    case(
        "codex search",
        Ingress::Responses,
        body,
        upstream,
        anthropic_provider,
    )
}

pub(super) fn message(text: &str) -> Value {
    json!({"type": "message", "role": "assistant", "status": "completed",
           "content": [{"type": "output_text", "text": text, "annotations": []}]})
}

pub(super) fn action(query: &str) -> Value {
    json!({"type": "search", "query": query, "queries": [query]})
}

pub(super) fn search(status: &str, action: Value) -> Value {
    json!({"type": "web_search_call", "status": status, "action": action})
}

fn searched(query: &str, urls: &[&str]) -> Value {
    let mut action = action(query);
    action["sources"] = urls
        .iter()
        .map(|url| json!({"type": "url", "url": url}))
        .collect();
    search("completed", action)
}

/// The output items of `client`, without the thinking item's signature.
fn items_of(client: &[u8], streamed: bool) -> Vec<Value> {
    let (mut items, status, usage) = responses_reply(client, streamed);
    assert_eq!(status, "completed");
    assert_eq!(
        usage,
        json!({"input_tokens": 3, "output_tokens": 9, "total_tokens": 12}),
        "a Responses usage has no place for the count"
    );
    for item in &mut items {
        item.as_object_mut()
            .expect("item")
            .remove("encrypted_content");
    }
    items
}

/// The ids of the search items of `client`, in order.
fn search_ids(client: &[u8], streamed: bool) -> Vec<String> {
    let reply = if streamed {
        event_payloads(client).last().expect("terminal")["response"].clone()
    } else {
        serde_json::from_slice(client).expect("response")
    };
    let output = reply["output"].as_array().expect("output").iter();
    let searches = output.filter(|item| item["type"] == "web_search_call");
    searches
        .map(|item| item["id"].as_str().expect("id").to_owned())
        .collect()
}

// ---------------------------------------------------------------------------
// Request
// ---------------------------------------------------------------------------

/// Codex's search goes out as Claude's own, whether it asks for a live or a
/// cached one; the function beside it and the choice are as before.
#[tokio::test]
async fn a_codex_search_reaches_claude_as_its_own_search_tool() {
    for live in [true, false] {
        for streamed in [false, true] {
            // Arrange
            let mut probe = searching(streamed, upstream(&[text("ok")], "end_turn", streamed));
            let search = json!({"type": "web_search", "external_web_access": live});
            probe.body = codex_turn(search, streamed);

            // Act
            let (_, client, bodies) = serve_recording(&probe).await;

            // Assert
            let context = format!("live={live}, streamed={streamed}");
            assert_eq!(bodies.len(), 1, "{context}");
            let body: Value = serde_json::from_slice(&bodies[0]).expect("upstream body");
            assert_eq!(
                body["tools"],
                json!([{"name": "shell", "input_schema": {"type": "object"}},
                       {"type": "web_search_20250305", "name": "web_search"}]),
                "{context}"
            );
            assert_eq!(body["tool_choice"], json!({"type": "auto"}), "{context}");
            assert_eq!(items_of(&client, streamed), [message("ok")], "{context}");
        }
    }
}

// ---------------------------------------------------------------------------
// Reply
// ---------------------------------------------------------------------------

struct Row {
    name: &'static str,
    blocks: Vec<Value>,
    items: Vec<Value>,
}

fn reply_rows() -> Vec<Row> {
    let thought = json!({"type": "thinking", "thinking": "hm", "signature": "sig"});
    let reasoning =
        json!({"type": "reasoning", "summary": [{"type": "summary_text", "text": "hm"}]});
    let cited = |part: &str| {
        json!({"type": "text", "text": part, "citations": [
            {"type": "web_search_result_location", "url": PAGE, "title": "t",
             "encrypted_index": ENCRYPTED, "cited_text": "c"}]})
    };
    let mut cited_message = message("It is open today.");
    cited_message["content"][0]["annotations"] = json!([{"type": "url_citation", "url": PAGE,
        "title": "t", "start_index": 6, "end_index": 10}]);
    vec![
        Row {
            name: "text, search, text",
            blocks: vec![
                text("Let me look."),
                used("srvtoolu_1", QUERY),
                found("srvtoolu_1", &[PAGE, OTHER_PAGE]),
                text("Open."),
            ],
            items: vec![
                message("Let me look."),
                searched(QUERY, &[PAGE, OTHER_PAGE]),
                message("Open."),
            ],
        },
        Row {
            name: "several searches",
            blocks: vec![
                used("srvtoolu_1", "one"),
                found("srvtoolu_1", &[PAGE]),
                text("Then."),
                used("srvtoolu_2", "two"),
                found("srvtoolu_2", &[OTHER_PAGE]),
                text("Both."),
            ],
            items: vec![
                searched("one", &[PAGE]),
                message("Then."),
                searched("two", &[OTHER_PAGE]),
                message("Both."),
            ],
        },
        Row {
            name: "results in another order than their searches",
            blocks: vec![
                used("srvtoolu_1", "one"),
                used("srvtoolu_2", "two"),
                found("srvtoolu_2", &[OTHER_PAGE]),
                found("srvtoolu_1", &[PAGE]),
                text("Both."),
            ],
            items: vec![
                searched("two", &[OTHER_PAGE]),
                searched("one", &[PAGE]),
                message("Both."),
            ],
        },
        Row {
            name: "a failed search beside a good one",
            blocks: vec![
                used("srvtoolu_1", "one"),
                failed("srvtoolu_1"),
                used("srvtoolu_2", "two"),
                found("srvtoolu_2", &[PAGE]),
                text("One."),
            ],
            items: vec![
                search("failed", action("one")),
                searched("two", &[PAGE]),
                message("One."),
            ],
        },
        Row {
            name: "an empty result list",
            blocks: vec![
                used("srvtoolu_1", "q"),
                found("srvtoolu_1", &[]),
                text("None."),
            ],
            items: vec![searched("q", &[]), message("None.")],
        },
        Row {
            name: "a search whose result never came",
            blocks: vec![text("Looking."), used("srvtoolu_1", "q"), text("Done.")],
            items: vec![
                message("Looking."),
                search("incomplete", action("q")),
                message("Done."),
            ],
        },
        Row {
            name: "a result with no search",
            blocks: vec![text("Look"), found("srvtoolu_9", &[PAGE]), text("ing.")],
            items: vec![message("Looking.")],
        },
        Row {
            name: "a result sent twice",
            blocks: vec![
                used("srvtoolu_1", "q"),
                found("srvtoolu_1", &[PAGE]),
                found("srvtoolu_1", &[OTHER_PAGE]),
                text("Open."),
            ],
            items: vec![searched("q", &[PAGE]), message("Open.")],
        },
        Row {
            name: "a search beside a function call",
            blocks: vec![
                used("srvtoolu_1", "q"),
                found("srvtoolu_1", &[PAGE]),
                text("Now run."),
                json!({"type": "tool_use", "id": "toolu_1", "name": "shell",
                       "input": {"cmd": "ls"}}),
            ],
            items: vec![
                searched("q", &[PAGE]),
                message("Now run."),
                json!({"type": "function_call", "call_id": "toolu_1", "name": "shell",
                       "arguments": "{\"cmd\":\"ls\"}"}),
            ],
        },
        Row {
            name: "thinking before a search",
            blocks: vec![
                thought.clone(),
                used("srvtoolu_1", "q"),
                found("srvtoolu_1", &[PAGE]),
                text("Open."),
            ],
            items: vec![reasoning.clone(), searched("q", &[PAGE]), message("Open.")],
        },
        Row {
            name: "thinking on both sides of a search",
            blocks: vec![
                text("Look"),
                thought.clone(),
                text("ing."),
                used("srvtoolu_1", "q"),
                found("srvtoolu_1", &[PAGE]),
                thought,
                text("Open."),
            ],
            items: vec![
                message("Looking."),
                reasoning.clone(),
                searched("q", &[PAGE]),
                reasoning,
                message("Open."),
            ],
        },
        Row {
            name: "another server tool beside a search",
            blocks: vec![
                used("srvtoolu_1", "q"),
                found("srvtoolu_1", &[PAGE]),
                json!({"type": "server_tool_use", "id": "srvtoolu_2", "name": "code_execution",
                       "input": {"code": "1"}}),
                json!({"type": "code_execution_tool_result", "tool_use_id": "srvtoolu_2",
                       "content": {"type": "encrypted_code_execution_result",
                                   "encrypted_stdout": ENCRYPTED}}),
                text("Open."),
            ],
            items: vec![searched("q", &[PAGE]), message("Open.")],
        },
        Row {
            name: "an answer split by its citations",
            blocks: vec![
                used("srvtoolu_1", "q"),
                found("srvtoolu_1", &[PAGE]),
                text("It is "),
                cited("open"),
                text(" today."),
            ],
            items: vec![searched("q", &[PAGE]), cited_message],
        },
    ]
}

/// Each search of a Claude reply reaches a Responses client as one item, in
/// its place among the text, with nothing only Claude can read. A stream's
/// closing event lists the items as they went out.
#[tokio::test]
async fn a_claude_search_reaches_a_responses_client_as_one_item_in_its_place() {
    for row in reply_rows() {
        for streamed in [false, true] {
            let stop = if row.name.contains("function call") {
                "tool_use"
            } else {
                "end_turn"
            };

            // Act
            let probe = searching(streamed, upstream(&row.blocks, stop, streamed));
            let client = received(&probe).await;

            // Assert
            let context = format!("{}, streamed={streamed}", row.name);
            let items = if streamed && row.name == "a search whose result never came" {
                // Only the end of a stream shows that none came.
                vec![message("Looking.Done."), search("incomplete", action("q"))]
            } else {
                row.items.clone()
            };
            assert_eq!(items_of(&client, streamed), items, "{context}");
            let ids = search_ids(&client, streamed);
            for (at, id) in ids.iter().enumerate() {
                let rest = id.strip_prefix(OWN_ID).unwrap_or_default();
                let is_plain = |c: char| c.is_ascii_alphanumeric() || c == '_';
                assert!(
                    !rest.is_empty() && rest.chars().all(is_plain),
                    "{context}: {id}"
                );
                assert!(!ids[..at].contains(id), "{context}: {id} twice");
            }
            let bytes = String::from_utf8_lossy(&client);
            for hidden in [
                ENCRYPTED,
                "encrypted_index",
                "cited_text",
                "web_search_requests",
            ] {
                assert!(!bytes.contains(hidden), "{context}: {hidden}");
            }
            // The reasoning item of thinking has a member of this name.
            if !row.name.contains("thinking") {
                assert!(!bytes.contains("encrypted_content"), "{context}");
            }
        }
    }
}

/// The output items a Responses client holds once the reply is over, however
/// it ended.
pub(super) fn output_of(client: &[u8], streamed: bool) -> Vec<Value> {
    let response = if streamed {
        event_payloads(client).pop().expect("terminal")["response"].clone()
    } else {
        serde_json::from_slice(client).expect("response")
    };
    response["output"].as_array().expect("output").clone()
}

/// A search that got no result is incomplete and takes nothing from another:
/// every other keeps its own result. A whole reply shows it where it was
/// called, a stream at the end.
#[tokio::test]
async fn a_search_without_a_result_leaves_the_others_theirs() {
    let (one, two, three) = ("srvtoolu_1", "srvtoolu_2", "srvtoolu_3");
    let open = |query: &str| search("incomplete", action(query));
    // (row, searches, items of a whole reply, items of a stream), each
    // followed by the answer in the reply and in the whole items
    let rows = [
        (
            "the first answered",
            vec![used(one, "a"), used(two, "b"), found(one, &[PAGE])],
            vec![open("b"), searched("a", &[PAGE])],
            (vec![searched("a", &[PAGE])], vec![open("b")]),
        ),
        (
            "the last answered",
            vec![used(one, "a"), used(two, "b"), found(two, &[PAGE])],
            vec![open("a"), searched("b", &[PAGE])],
            (vec![searched("b", &[PAGE])], vec![open("a")]),
        ),
        (
            "the middle of three answered",
            vec![
                used(one, "a"),
                used(two, "b"),
                used(three, "c"),
                found(two, &[PAGE]),
            ],
            vec![open("a"), open("c"), searched("b", &[PAGE])],
            (vec![searched("b", &[PAGE])], vec![open("a"), open("c")]),
        ),
        (
            "one id twice, one result",
            vec![used(one, "a"), used(one, "b"), found(one, &[PAGE])],
            vec![open("b"), searched("a", &[PAGE])],
            (vec![searched("a", &[PAGE])], vec![open("b")]),
        ),
        (
            "one id twice, two results",
            vec![
                used(one, "a"),
                used(one, "b"),
                found(one, &[PAGE]),
                found(one, &[OTHER_PAGE]),
            ],
            vec![searched("a", &[PAGE]), searched("b", &[OTHER_PAGE])],
            (
                vec![searched("a", &[PAGE]), searched("b", &[OTHER_PAGE])],
                vec![],
            ),
        ),
        (
            "a result before its search",
            vec![found(one, &[PAGE]), used(one, "a"), text("So:")],
            vec![open("a"), message("So:Done.")],
            (vec![message("So:Done.")], vec![open("a")]),
        ),
    ];
    for (row, searches, whole, (before, after)) in rows {
        for stop in ["end_turn", "pause_turn"] {
            for streamed in [false, true] {
                // Arrange
                let blocks = [&searches[..], &[text("Done.")]].concat();
                let answered = whole.contains(&message("So:Done."));
                let answer = (!answered).then(|| message("Done."));
                let expected: Vec<Value> = if streamed {
                    let items = before.iter().cloned().chain(answer);
                    items.chain(after.clone()).collect()
                } else {
                    whole.iter().cloned().chain(answer).collect()
                };

                // Act
                let probe = searching(streamed, upstream(&blocks, stop, streamed));
                let mut items = output_of(&received(&probe).await, streamed);

                // Assert
                for item in &mut items {
                    item.as_object_mut().expect("item").remove("id");
                }
                assert_eq!(items, expected, "{row}, {stop}, streamed={streamed}");
            }
        }
    }
}

/// A block whose stop never came, or named another block, is over when the
/// next one starts or the reply ends: the client gets what it gets of the
/// same reply with every stop in place.
#[tokio::test]
async fn a_block_that_never_closed_loses_nothing_of_a_reply_that_ended() {
    let cited = |part: &str| {
        json!({"type": "text", "text": part, "citations": [
            {"type": "web_search_result_location", "url": PAGE, "title": "t",
             "encrypted_index": ENCRYPTED, "cited_text": "c"}]})
    };
    let blocks = [
        cited("a"),
        text("b"),
        cited("c"),
        used("srvtoolu_1", QUERY),
        found("srvtoolu_1", &[PAGE]),
        cited("d"),
        used("srvtoolu_2", "two"),
        found("srvtoolu_2", &[OTHER_PAGE]),
    ];
    let annotation = |start: usize, end: usize| {
        json!({"type": "url_citation", "url": PAGE, "title": "t",
               "start_index": start, "end_index": end})
    };
    for stop in ["end_turn", "pause_turn"] {
        let all = frames(&blocks, stop);
        let intact = output_of(&received(&searching(true, named_sse(&all))).await, true);
        let statuses: Vec<&Value> = intact.iter().map(|item| &item["status"]).collect();
        assert_eq!(statuses, ["completed"; 4], "{intact:?}");
        assert_eq!(
            intact[0]["content"][0]["annotations"],
            json!([annotation(0, 1), annotation(2, 3)])
        );
        assert_eq!(
            intact[2]["content"][0]["annotations"],
            json!([annotation(0, 1)])
        );
        for index in 0..blocks.len() {
            for named in [None, Some(99)] {
                // Arrange
                let is_stop = |f: &Value| f["type"] == "content_block_stop" && f["index"] == index;
                let broken: Vec<Value> = all
                    .iter()
                    .filter_map(|frame| match named {
                        _ if !is_stop(frame) => Some(frame.clone()),
                        None => None,
                        Some(other) => Some(json!({"type": "content_block_stop", "index": other})),
                    })
                    .collect();

                // Act
                let client = received(&searching(true, named_sse(&broken))).await;

                // Assert
                let context = format!("block {index}, stop names {named:?}, {stop}");
                assert_eq!(output_of(&client, true), intact, "{context}");
                let kind = "response.output_text.annotation.added";
                let added = event_payloads(&client);
                let added = added.iter().filter(|event| event["type"] == kind);
                assert_eq!(added.count(), 3, "{context}");
            }
        }
    }
}

/// The text around a search streams on as it did, and thinking that comes
/// inside a message still follows it.
#[tokio::test]
async fn a_streamed_search_goes_out_when_its_result_closes() {
    let thought = json!({"type": "thinking", "thinking": "hm", "signature": "sig"});
    let blocks = [
        text("a"),
        thought.clone(),
        text("b"),
        used("srvtoolu_1", "q"),
        found("srvtoolu_1", &[PAGE]),
        thought,
        text("c"),
    ];

    // Act
    let client = received(&searching(true, upstream(&blocks, "end_turn", true))).await;

    // Assert
    let reasoning =
        json!({"type": "reasoning", "summary": [{"type": "summary_text", "text": "hm"}]});
    assert_eq!(
        items_of(&client, true),
        [
            message("ab"),
            reasoning.clone(),
            searched("q", &[PAGE]),
            reasoning,
            message("c")
        ]
    );
    let deltas: Vec<Value> = event_payloads(&client)
        .iter()
        .filter(|event| event["type"] == "response.output_text.delta")
        .map(|event| json!([event["output_index"], event["delta"]]))
        .collect();
    assert_eq!(deltas, [json!([0, "a"]), json!([0, "b"]), json!([4, "c"])]);
}

/// A result past the capture limit keeps its addresses, and a later search is
/// not affected. Addresses past it are left out; when none fits the item
/// lists no sources, which is not the empty list of a search without hits.
#[tokio::test]
async fn an_oversized_result_keeps_its_addresses_and_spoils_nothing_after_it() {
    let bulk = "x".repeat(5 * 1024 * 1024);
    let large = json!([
        {"type": "web_search_result", "url": PAGE, "encrypted_content": bulk},
        {"type": "web_search_result", "url": OTHER_PAGE, "encrypted_content": bulk}]);
    let long = format!("https://example.com/{}", "a".repeat(300 * 1024));
    let rows = [
        (
            "large copy",
            result("srvtoolu_1", large),
            searched("q", &[PAGE, OTHER_PAGE]),
        ),
        (
            "long address",
            found("srvtoolu_1", &[&long, PAGE]),
            searched("q", &[PAGE]),
        ),
        (
            "only a long one",
            found("srvtoolu_1", &[&long]),
            search("completed", action("q")),
        ),
    ];
    for (name, oversized, expected) in rows {
        for streamed in [false, true] {
            let blocks = [
                used("srvtoolu_1", "q"),
                oversized.clone(),
                used("srvtoolu_2", "two"),
                found("srvtoolu_2", &[OTHER_PAGE]),
                text("Yes."),
            ];

            // Act
            let probe = searching(streamed, upstream(&blocks, "end_turn", streamed));
            let client = received(&probe).await;

            // Assert
            let items = [
                expected.clone(),
                searched("two", &[OTHER_PAGE]),
                message("Yes."),
            ];
            assert_eq!(
                items_of(&client, streamed),
                items,
                "{name}, streamed={streamed}"
            );
            let bytes = String::from_utf8_lossy(&client);
            assert!(!bytes.contains("encrypted_"), "{name}, streamed={streamed}");
        }
    }
}

/// A whole reply that holds no search, and any reply of a Bedrock or Mantle
/// target, is as it was: what Claude's server tools sent goes out as it came.
/// A stream sends none of it.
#[tokio::test]
async fn a_reply_that_is_not_converted_keeps_its_blocks() {
    let code = [
        json!({"type": "server_tool_use", "id": "srvtoolu_1", "name": "code_execution",
               "input": {"code": "1"}}),
        json!({"type": "code_execution_tool_result", "tool_use_id": "srvtoolu_1",
               "content": {"type": "code_execution_result", "stdout": "1"}}),
        text("Done."),
    ];
    let search = [
        used("srvtoolu_1", "q"),
        found("srvtoolu_1", &[PAGE]),
        text("Done."),
    ];
    for streamed in [false, true] {
        let stop = ("end_turn", Value::Null);
        let invoke = MessagesLane::BedrockInvoke.answering(
            Ingress::Responses,
            streamed,
            &messages_body(&search, stop.clone()),
            &messages_frames(&search, stop),
        );
        let mut mantle = searching(streamed, upstream(&search, "end_turn", streamed));
        mantle.egress = Egress::AnthropicMantle;
        let direct = searching(streamed, upstream(&code, "end_turn", streamed));
        let rows = [
            ("direct", direct, &code),
            ("invoke", invoke, &search),
            ("mantle", mantle, &search),
        ];
        for (name, probe, blocks) in rows {
            // Act
            let client = received(&probe).await;

            // Assert
            let output = if streamed {
                event_payloads(&client).last().expect("terminal")["response"]["output"].clone()
            } else {
                serde_json::from_slice::<Value>(&client).expect("response")["output"].clone()
            };
            let mut expected = vec![message("Done.")];
            if !streamed {
                expected.extend(blocks[..2].iter().cloned());
            }
            assert_eq!(output, json!(expected), "{name}, streamed={streamed}");
        }
    }
}

/// A stream cut before a search has its result shows no search and ends as
/// any cut stream does.
#[tokio::test]
async fn a_stream_cut_during_a_search_shows_no_search() {
    let blocks = [
        text("Looking."),
        used("srvtoolu_1", "q"),
        found("srvtoolu_1", &[PAGE]),
    ];
    let all = frames(&blocks, "end_turn");
    let at = |kind: &str, index: u64| {
        let is_it = |f: &Value| f["type"] == kind && f["index"] == index;
        all.iter().position(is_it).expect("frame") + 1
    };
    let kinds = |client: &[u8]| -> Vec<Value> {
        event_payloads(client)
            .iter()
            .map(|e| e["type"].clone())
            .collect()
    };
    let before = received(&searching(
        true,
        named_sse(&all[..at("content_block_stop", 0)]),
    ))
    .await;
    assert_eq!(kinds(&before).last(), Some(&json!("response.failed")));
    let cited = json!({"type": "text", "text": "Looking.", "citations": [
        {"type": "web_search_result_location", "url": PAGE, "title": "t",
         "encrypted_index": ENCRYPTED, "cited_text": "c"}]});
    let cited = frames(&[cited], "end_turn");
    let is_delta = |f: &Value| f["type"] == "content_block_delta";
    let open = cited.iter().rposition(is_delta).expect("a delta") + 1;
    let client = received(&searching(true, named_sse(&cited[..open]))).await;
    assert_eq!(kinds(&client), kinds(&before), "cut inside a cited block");
    for (kind, index) in [
        ("content_block_start", 1),
        ("content_block_delta", 1),
        ("content_block_stop", 1),
        ("content_block_start", 2),
    ] {
        // Act
        let client = received(&searching(true, named_sse(&all[..at(kind, index)]))).await;

        // Assert
        assert_eq!(kinds(&client), kinds(&before), "cut after {kind} {index}");
    }
}

/// A converted reply teaches what Claude's own blocks do: a search that ran
/// proves the target can search, a failed one says nothing, and a forced
/// search that is absent is suspected.
#[tokio::test]
async fn a_converted_reply_proves_search_only_when_one_ran() {
    let forced = json!({"type": "function", "name": "web_search"});
    let rows: [(&str, &'static [bool], &[bool]); 3] = [
        ("found", &[true], &[true]),
        ("failed", &[false], &[]),
        ("failed, then found", &[false, true], &[true]),
    ];
    for streamed in [false, true] {
        for choice in [json!("auto"), forced.clone()] {
            for (name, searches, proves) in rows {
                // Arrange
                let mut probe = searching(streamed, claude_searches(searches, streamed));
                probe.body["tool_choice"] = choice.clone();

                // Act
                let learned = learned_about_search(&probe).await;

                // Assert
                let want: Vec<Verdict> = proves.iter().map(|_| Verdict::VerifiedWorking).collect();
                assert_eq!(learned, want, "{name}, {choice}, streamed={streamed}");
            }
        }
    }
    let mut probe = searching(false, claude_searches(&[], false));
    probe.body["tool_choice"] = forced;
    let learned = learned_about_search(&probe).await;
    assert!(
        matches!(learned[..], [Verdict::LearnedBroken(_)]),
        "{learned:?}"
    );
}

/// Only a search item proves a search, whatever id an upstream gives another.
#[tokio::test]
async fn an_item_of_another_type_proves_no_search() {
    let id = format!("{OWN_ID}1_x");
    for streamed in [false, true] {
        // Arrange
        let call = json!({"type": "custom_tool_call", "id": id, "status": "completed",
                          "call_id": "c", "name": "n", "input": "i"});
        let response = |status: &str, output: Value| {
            json!({"id": "resp_1", "object": "response", "created_at": 1_700_000_000_i64,
                   "status": status, "model": UPSTREAM, "output": output,
                   "usage": {"input_tokens": 30, "input_tokens_details": {"cached_tokens": 5},
                             "output_tokens": 10, "total_tokens": 40}})
        };
        let openai = named_sse(&[
            json!({"type": "response.created", "response": response("in_progress", json!([]))}),
            json!({"type": "response.output_item.added", "output_index": 0, "item": call}),
            json!({"type": "response.output_item.done", "output_index": 0, "item": call}),
            json!({"type": "response.completed", "response": response("completed", json!([call]))}),
        ]);
        let mut native = searching(streamed, openai);
        native.egress = Egress::Entry(responses_provider);
        let blocks = [
            json!({"type": "future_block", "id": id, "status": "completed"}),
            text("a"),
        ];
        let mut claude = messages_body(&blocks, ("end_turn", Value::Null));
        claude["usage"]["cache_read_input_tokens"] = json!(5);
        let claude = searching(false, ResponseTemplate::new(200).set_body_json(claude));

        for (name, probe) in [("openai", native), ("claude", claude)] {
            // Act
            let learned = learned_about_search(&probe).await;

            // Assert
            assert!(
                learned.is_empty(),
                "{name}, streamed={streamed}: {learned:?}"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// The reply sent back as history
// ---------------------------------------------------------------------------

/// The search item of a Claude reply goes back to no Claude-format upstream
/// and leaves no trace in the prompt. OpenAI gets it as the client sent it.
#[tokio::test]
async fn a_converted_search_item_sent_back_reaches_openai_alone() {
    let blocks = [
        text("Let me look."),
        used("srvtoolu_1", QUERY),
        found("srvtoolu_1", &[PAGE]),
        text("Open."),
    ];
    for streamed in [false, true] {
        // Arrange
        let reply = upstream(&blocks, "end_turn", streamed);
        let client = received(&searching(streamed, reply)).await;
        let output = if streamed {
            event_payloads(&client).last().expect("terminal")["response"]["output"].clone()
        } else {
            serde_json::from_slice::<Value>(&client).expect("response")["output"].clone()
        };
        let sent = output[1].clone();
        assert_eq!(sent["type"], "web_search_call", "a converted reply");
        let user = |text: &str| json!({"type": "message", "role": "user", "content": text});
        let mut input = vec![user("first")];
        input.extend(output.as_array().expect("output").iter().cloned());
        input.push(user("more"));
        let input = Value::Array(input);
        let session = Session::with([
            ("anthropic-api", anthropic_complete()),
            ("invoke", anthropic_complete()),
            ("responses", responses_stream()),
        ])
        .await;

        for target in ["anthropic-api", "invoke"] {
            // Act
            session.responses_client_bytes(target, &input, false).await;

            // Assert
            let body = session.upstream_body(target).await;
            let turns = body["messages"].as_array().expect("turns");
            let texts: Vec<(&str, Vec<&str>)> = turns
                .iter()
                .map(|turn| {
                    let content = &turn["content"];
                    let texts = match content.as_array() {
                        Some(parts) => parts.iter().filter_map(|p| p["text"].as_str()).collect(),
                        None => content.as_str().into_iter().collect(),
                    };
                    (turn["role"].as_str().expect("role"), texts)
                })
                .collect();
            assert_eq!(texts[0], ("user", vec!["first"]), "{target}");
            let answers: Vec<&str> = texts[1..texts.len() - 1]
                .iter()
                .flat_map(|(role, texts)| {
                    assert_eq!(*role, "assistant", "{target}");
                    texts.clone()
                })
                .collect();
            assert_eq!(answers.concat(), "Let me look.Open.", "{target}");
            assert_eq!(texts.last(), Some(&("user", vec!["more"])), "{target}");
            for trace in [OWN_ID, "web_search", PAGE] {
                assert!(!body.to_string().contains(trace), "{target}: {trace}");
            }
        }

        // Act
        session
            .responses_client_bytes("responses", &input, false)
            .await;

        // Assert
        let body = session.upstream_body("responses").await;
        assert_eq!(body["input"][2], sent, "streamed={streamed}");
    }
}
