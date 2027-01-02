//! A Messages client's hosted web search served by a direct OpenAI Responses
//! target: the body the upstream receives, the blocks, usage and ledger row
//! the reply becomes, whole and streamed, and what each upstream gets when
//! the client sends that reply back as history. Every request runs through
//! the real `ingress_handle`. Upstreams are loopback mocks; no test leaves
//! the host.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::{Bytes, to_bytes};
use routectl_core::capability::{FailurePhase, PROMPT_CACHING, Verdict, WEB_SEARCH};
use routectl_usage::CHANNEL_CAPACITY;
use routectl_usage::test_support::start_writer;
use serde_json::{Value, json};
use wiremock::ResponseTemplate;

use super::ingress_handle::ingress_handle;
use super::reply_block_order_e2e_tests::Session;
use super::reply_content_e2e_tests::{
    chat_reply, messages_body, messages_frames, messages_reply, named_sse, received, request,
};
use super::reply_lane_content_e2e_tests::{item_added, item_done};
use super::zero_detection_tests::{
    ALIAS, Case, Egress, Ingress, UPSTREAM, anthropic_complete, anthropic_provider, case,
    chat_complete, converse_complete, event_payloads, json_headers, responses_provider,
    responses_stream, serve_recording,
};
use crate::ingress::anthropic::AnthropicIngress;
use crate::ingress::openai_responses::ResponsesIngress;
use crate::server::AppState;
use crate::server::request_id::RequestId;

const PAGE: &str = "https://example.com/caf\u{e9}";
const OTHER_PAGE: &str = "https://example.org/b";
const TITLE: &str = "Caf\u{e9} \u{6771}\u{4eac}";
const QUERY: &str = "caf\u{e9} \u{6771}\u{4eac} hours";
const OWN_ID: &str = "srvtoolu_routectl_";

// ---------------------------------------------------------------------------
// Upstream replies
// ---------------------------------------------------------------------------

fn sources(urls: &[&str]) -> Value {
    urls.iter()
        .map(|url| json!({"type": "url", "url": url}))
        .collect()
}

fn search_item(id: &str, status: &str, action: Value) -> Value {
    json!({"type": "web_search_call", "id": id, "status": status, "action": action})
}

fn found(id: &str, query: &str, urls: &[&str]) -> Value {
    let action = json!({"type": "search", "query": query, "queries": [query, "unused"],
                        "sources": sources(urls)});
    search_item(id, "completed", action)
}

fn text_item(id: &str, text: &str, cited: &[(&str, &str)]) -> Value {
    let annotations: Vec<Value> = cited
        .iter()
        .map(|(url, title)| {
            json!({"type": "url_citation", "url": url, "title": title,
                   "start_index": 0, "end_index": 1})
        })
        .collect();
    json!({"type": "message", "id": id, "role": "assistant", "status": "completed",
           "content": [{"type": "output_text", "text": text, "annotations": annotations,
                        "logprobs": []}]})
}

fn response(status: &str, output: &[Value]) -> Value {
    json!({"id": "resp_1", "object": "response", "created_at": 1_700_000_000_i64,
           "status": status, "model": UPSTREAM, "output": output,
           "usage": {"input_tokens": 30, "output_tokens": 10, "total_tokens": 40}})
}

/// The events that stream `item` at `index`, in the order OpenAI sends them.
/// An item that never finished gets no done event.
fn item_events(index: usize, item: &Value) -> Vec<Value> {
    if item["type"] == "message" {
        let opening = json!({"type": "message", "id": item["id"], "role": "assistant",
                             "status": "in_progress", "content": []});
        let mut events = vec![
            item_added(index, opening),
            json!({"type": "response.output_text.delta", "output_index": index,
                   "content_index": 0, "item_id": item["id"],
                   "delta": item["content"][0]["text"]}),
        ];
        for annotation in item["content"][0]["annotations"].as_array().expect("list") {
            events.push(json!({"type": "response.output_text.annotation.added",
                "output_index": index, "content_index": 0, "annotation_index": 0,
                "item_id": item["id"], "annotation": annotation}));
        }
        events.push(item_done(index, item));
        return events;
    }
    let opening = json!({"type": item["type"], "id": item["id"], "status": "in_progress"});
    let progress = |step: &str| {
        json!({"type": format!("response.web_search_call.{step}"),
               "output_index": index, "item_id": item["id"]})
    };
    let mut events = vec![
        item_added(index, opening),
        progress("in_progress"),
        progress("searching"),
    ];
    if item["status"] != "in_progress" {
        events.extend([progress("completed"), item_done(index, item)]);
    }
    events
}

fn created() -> Value {
    json!({"type": "response.created", "response": response("in_progress", &[])})
}

/// A reply of `items`. The Responses egress always reads a stream, so one
/// upstream serves a whole and a streamed client. The terminal body lists the
/// items only when `listed`: the ChatGPT login sends it empty.
fn upstream(items: &[Value], listed: bool) -> ResponseTemplate {
    let mut frames = vec![created()];
    for (index, item) in items.iter().enumerate() {
        frames.extend(item_events(index, item));
    }
    let output = if listed { items } else { &[] };
    frames.push(json!({"type": "response.completed",
                       "response": response("completed", output)}));
    named_sse(&frames)
}

// ---------------------------------------------------------------------------
// The client
// ---------------------------------------------------------------------------

/// The search request Claude Code sends, with `choice` when it sends one.
fn search_request(choice: Option<&Value>, streamed: bool) -> Value {
    let mut body = json!({"model": ALIAS, "max_tokens": 64, "stream": streamed,
        "messages": [{"role": "user", "content": "Perform a web search"}],
        "tools": [{"type": "web_search_20250305", "name": "web_search", "max_uses": 8}]});
    if let Some(choice) = choice {
        body["tool_choice"] = choice.clone();
    }
    body
}

fn searching(streamed: bool, upstream: ResponseTemplate) -> Case {
    case(
        "search",
        Ingress::Anthropic,
        search_request(None, streamed),
        upstream,
        responses_provider,
    )
}

/// The blocks, stop reason and usage of a Messages reply, with the streamed
/// input of a server tool put together as a client does.
fn blocks_of(client: &[u8], streamed: bool) -> (Vec<Value>, Value, Value) {
    let (mut blocks, stop, usage) = messages_reply(client, streamed);
    if streamed {
        for event in event_payloads(client) {
            if event["delta"]["type"] != "input_json_delta" {
                continue;
            }
            let index = event["index"].as_u64().expect("index") as usize;
            if blocks[index]["type"] == "server_tool_use" {
                assert_eq!(
                    blocks[index]["input"],
                    json!({}),
                    "input arrives as a delta"
                );
                let input = event["delta"]["partial_json"].as_str().expect("json text");
                blocks[index]["input"] = serde_json::from_str(input).expect("whole input");
            }
        }
    }
    (blocks, stop, usage)
}

/// `blocks` with each converted search's id checked and replaced by its
/// place among the searches.
fn with_plain_ids(mut blocks: Vec<Value>, context: &str) -> Vec<Value> {
    let mut seen = BTreeSet::new();
    let mut open: Option<String> = None;
    for block in &mut blocks {
        match block["type"].as_str().expect("type") {
            "server_tool_use" => {
                let id = block["id"].as_str().expect("id").to_owned();
                let rest = id.strip_prefix(OWN_ID).unwrap_or_default();
                let is_plain = |c: char| c.is_ascii_alphanumeric() || c == '_';
                assert!(
                    !rest.is_empty() && rest.chars().all(is_plain),
                    "{context}: {id}"
                );
                assert!(seen.insert(id.clone()), "{context}: {id} twice");
                open = Some(id);
                block["id"] = json!(seen.len());
            }
            "web_search_tool_result" => {
                assert_eq!(block["tool_use_id"].as_str(), open.as_deref(), "{context}");
                block["tool_use_id"] = json!(seen.len());
            }
            _ => {}
        }
    }
    blocks
}

fn text(text: &str) -> Value {
    json!({"type": "text", "text": text})
}

fn search_blocks(place: usize, query: &str, content: &Value) -> [Value; 2] {
    [
        json!({"type": "server_tool_use", "id": place, "name": "web_search",
               "input": {"query": query}}),
        json!({"type": "web_search_tool_result", "tool_use_id": place, "content": content}),
    ]
}

fn results(pages: &[(&str, &str)]) -> Value {
    pages
        .iter()
        .map(|(url, title)| json!({"type": "web_search_result", "url": url, "title": title}))
        .collect()
}

fn unavailable() -> Value {
    json!({"type": "web_search_tool_result_error", "error_code": "unavailable"})
}

// ---------------------------------------------------------------------------
// Request
// ---------------------------------------------------------------------------

/// Claude Code's search goes out as OpenAI's own, whatever its version says
/// in `tool_choice`: only the choice differs. The limit on searches goes out
/// with an API key alone.
#[tokio::test]
async fn a_claude_code_search_reaches_openai_as_its_own_search_tool() {
    let choices = [
        ("no choice", None, Value::Null),
        ("auto", Some(json!({"type": "auto"})), json!("auto")),
        (
            "forced",
            Some(json!({"type": "tool", "name": "web_search"})),
            json!({"type": "web_search"}),
        ),
    ];
    let logins = [
        ("api key", Egress::Entry(responses_provider), json!(8)),
        ("chatgpt login", Egress::ResponsesChatgptOauth, Value::Null),
    ];
    for (choice, sent, expected) in &choices {
        for (login, egress, limit) in &logins {
            for streamed in [false, true] {
                // Arrange
                let mut probe = searching(streamed, responses_stream());
                probe.body = search_request(sent.as_ref(), streamed);
                probe.egress = *egress;

                // Act
                let (_, client, bodies) = serve_recording(&probe).await;

                // Assert
                let context = format!("{choice}, {login}, streamed={streamed}");
                let [body] = bodies.as_slice() else {
                    panic!("{context}: {} requests", bodies.len());
                };
                let body: Value = serde_json::from_slice(body).expect("upstream body");
                assert_eq!(body["tools"], json!([{"type": "web_search"}]), "{context}");
                assert_eq!(&body["tool_choice"], expected, "{context}");
                assert_eq!(&body["max_tool_calls"], limit, "{context}");
                assert_eq!(
                    body["include"],
                    json!([
                        "reasoning.encrypted_content",
                        "web_search_call.action.sources"
                    ]),
                    "{context}"
                );
                let (blocks, stop, usage) = blocks_of(&client, streamed);
                assert_eq!(
                    (blocks, stop),
                    (vec![text("ok")], json!("end_turn")),
                    "{context}"
                );
                assert_eq!(
                    usage["server_tool_use"],
                    Value::Null,
                    "{context}: no search ran"
                );
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Reply
// ---------------------------------------------------------------------------

struct Row {
    name: &'static str,
    items: Vec<Value>,
    /// The client's blocks, given the title of [`PAGE`] in this mode.
    blocks: fn(title: &str) -> Vec<Value>,
    searches: u64,
}

fn reply_rows() -> Vec<Row> {
    vec![
        Row {
            name: "text, search, text",
            items: vec![
                text_item("msg_1", "Let me look.", &[]),
                found("ws_1", QUERY, &[PAGE, OTHER_PAGE]),
                text_item("msg_2", "Open.", &[(PAGE, TITLE)]),
            ],
            blocks: |title| {
                let pages = results(&[(PAGE, title), (OTHER_PAGE, OTHER_PAGE)]);
                let [used, result] = search_blocks(1, QUERY, &pages);
                vec![text("Let me look."), used, result, text("Open.")]
            },
            searches: 1,
        },
        Row {
            name: "several searches",
            items: vec![
                found("ws_1", "one", &[PAGE]),
                found("ws_2", "two", &[OTHER_PAGE]),
                text_item("msg_1", "Both.", &[(PAGE, TITLE)]),
            ],
            blocks: |title| {
                let [first, first_result] = search_blocks(1, "one", &results(&[(PAGE, title)]));
                let second = results(&[(OTHER_PAGE, OTHER_PAGE)]);
                let [second, second_result] = search_blocks(2, "two", &second);
                vec![first, first_result, second, second_result, text("Both.")]
            },
            searches: 2,
        },
        Row {
            name: "a failed search beside a good one",
            items: vec![
                search_item(
                    "ws_1",
                    "failed",
                    json!({"type": "search", "query": "one", "sources": sources(&[PAGE])}),
                ),
                found("ws_2", "two", &[OTHER_PAGE]),
                text_item("msg_1", "One.", &[]),
            ],
            blocks: |_| {
                let [failed, error] = search_blocks(1, "one", &unavailable());
                let good = results(&[(OTHER_PAGE, OTHER_PAGE)]);
                let [good, result] = search_blocks(2, "two", &good);
                vec![failed, error, good, result, text("One.")]
            },
            searches: 1,
        },
        Row {
            name: "an empty source list",
            items: vec![found("ws_1", "q", &[]), text_item("msg_1", "None.", &[])],
            blocks: |_| {
                let [used, result] = search_blocks(1, "q", &json!([]));
                vec![used, result, text("None.")]
            },
            searches: 1,
        },
        Row {
            name: "no source list",
            items: vec![
                search_item("ws_1", "completed", json!({"type": "search", "query": "q"})),
                text_item("msg_1", "None.", &[]),
            ],
            blocks: |_| {
                let [used, result] = search_blocks(1, "q", &unavailable());
                vec![used, result, text("None.")]
            },
            searches: 1,
        },
        Row {
            name: "no action",
            items: vec![
                json!({"type": "web_search_call", "id": "ws_1", "status": "completed"}),
                text_item("msg_1", "None.", &[]),
            ],
            blocks: |_| {
                let [used, result] = search_blocks(1, "", &unavailable());
                vec![used, result, text("None.")]
            },
            searches: 1,
        },
        Row {
            name: "only a list of queries",
            items: vec![
                search_item(
                    "ws_1",
                    "completed",
                    json!({"type": "search", "queries": ["first", "second"],
                           "sources": sources(&[OTHER_PAGE])}),
                ),
                text_item("msg_1", "Yes.", &[]),
            ],
            blocks: |_| {
                let pages = results(&[(OTHER_PAGE, OTHER_PAGE)]);
                let [used, result] = search_blocks(1, "first", &pages);
                vec![used, result, text("Yes.")]
            },
            searches: 1,
        },
        Row {
            name: "sources that are no page",
            items: vec![
                search_item(
                    "ws_1",
                    "completed",
                    json!({"type": "search", "query": "q", "sources": [
                        {"type": "api", "name": "weather"}, {"type": "url", "url": 7}, "text",
                        {"type": "url", "url": OTHER_PAGE}]}),
                ),
                text_item("msg_1", "Yes.", &[]),
            ],
            blocks: |_| {
                let pages = results(&[(OTHER_PAGE, OTHER_PAGE)]);
                let [used, result] = search_blocks(1, "q", &pages);
                vec![used, result, text("Yes.")]
            },
            searches: 1,
        },
        Row {
            name: "pages opened and searched in",
            items: vec![
                search_item(
                    "ws_1",
                    "completed",
                    json!({"type": "open_page", "url": PAGE}),
                ),
                search_item(
                    "ws_2",
                    "completed",
                    json!({"type": "find_in_page", "url": PAGE, "pattern": "p"}),
                ),
                text_item("msg_1", "Read.", &[]),
            ],
            blocks: |_| vec![text("Read.")],
            searches: 0,
        },
        Row {
            name: "a search that never finished",
            items: vec![
                search_item(
                    "ws_1",
                    "in_progress",
                    json!({"type": "search", "query": "q", "sources": []}),
                ),
                text_item("msg_1", "Cut.", &[]),
            ],
            blocks: |_| {
                let [used, result] = search_blocks(1, "q", &unavailable());
                vec![used, result, text("Cut.")]
            },
            searches: 0,
        },
    ]
}

/// Each search of an OpenAI reply reaches a Messages client as Claude's own
/// two blocks, in its place, and is counted once. A stream sends a search
/// before the text that names its pages, so there the address is the title.
#[tokio::test]
async fn an_openai_search_reaches_a_messages_client_as_claude_search_blocks() {
    for row in reply_rows() {
        for listed in [true, false] {
            for streamed in [false, true] {
                let unfinished = row.name == "a search that never finished";

                // Act
                let probe = searching(streamed, upstream(&row.items, listed));
                let client = received(&probe).await;

                // Assert
                let context = format!("{}, listed={listed}, streamed={streamed}", row.name);
                let (blocks, stop, usage) = blocks_of(&client, streamed);
                let title = if streamed { PAGE } else { TITLE };
                let mut expected = (row.blocks)(title);
                if unfinished && (streamed || !listed) {
                    // Only the end of the reply shows that it never did.
                    expected.rotate_right(1);
                }
                if unfinished && !listed {
                    // Its opening does not name the query.
                    expected[1]["input"]["query"] = json!("");
                }
                assert_eq!(with_plain_ids(blocks, &context), expected, "{context}");
                assert_eq!(stop, json!("end_turn"), "{context}");
                let counted = match row.searches {
                    0 => Value::Null,
                    n => json!({"web_search_requests": n}),
                };
                assert_eq!(usage["server_tool_use"], counted, "{context}");
                assert!(
                    !String::from_utf8_lossy(&client).contains("url_citation"),
                    "{context}: citations are not sent"
                );
            }
        }
    }
}

/// Sources past the capture limit are left out; those that fit stay. When
/// none fits the search reads as failed, never as one that found nothing.
#[tokio::test]
async fn an_oversized_source_list_is_cut_and_never_reads_as_empty() {
    let long = format!("https://example.com/{}", "a".repeat(300 * 1024));
    let rows = [
        ("beside a short one", vec![OTHER_PAGE, long.as_str()], true),
        ("alone", vec![long.as_str()], false),
    ];
    for (name, urls, fits) in rows {
        for streamed in [false, true] {
            // Act
            let items = [found("ws_1", "q", &urls), text_item("msg_1", "x", &[])];
            let client = received(&searching(streamed, upstream(&items, true))).await;

            // Assert
            let context = format!("{name}, streamed={streamed}");
            let content = if fits {
                results(&[(OTHER_PAGE, OTHER_PAGE)])
            } else {
                unavailable()
            };
            let [used, result] = search_blocks(1, "q", &content);
            let blocks = with_plain_ids(blocks_of(&client, streamed).0, &context);
            assert_eq!(blocks, [used, result, text("x")], "{context}");
        }
    }
}

/// A stream cut while a search was running shows no search and ends as any
/// cut stream does.
#[tokio::test]
async fn a_stream_cut_during_a_search_shows_no_search() {
    let mut frames = vec![created()];
    frames.extend(item_events(0, &text_item("msg_1", "Looking.", &[])));
    let cut = received(&searching(true, named_sse(&frames))).await;
    let running = search_item("ws_1", "in_progress", Value::Null);
    frames.extend(item_events(1, &running));

    // Act
    let client = received(&searching(true, named_sse(&frames))).await;

    // Assert
    let kinds = |client: &[u8]| -> Vec<Value> {
        event_payloads(client)
            .iter()
            .map(|event| event["type"].clone())
            .collect()
    };
    assert_eq!(kinds(&client).last(), Some(&json!("error")));
    assert_eq!(kinds(&client), kinds(&cut));
}

/// A call still open when a search finishes keeps its own block.
#[tokio::test]
async fn a_search_beside_a_client_call_keeps_both_whole() {
    let call = json!({"type": "function_call", "id": "fc_1", "call_id": "call_a",
                      "name": "weather", "arguments": "{\"city\":\"Oslo\"}",
                      "status": "completed"});
    let search = found("ws_1", "q", &[OTHER_PAGE]);
    let mut opening = call.clone();
    opening["arguments"] = json!("");
    let mut frames = vec![created(), item_added(0, opening)];
    frames.push(
        json!({"type": "response.function_call_arguments.delta", "output_index": 0,
                       "item_id": "fc_1", "delta": "{\"city\":"}),
    );
    frames.extend(item_events(1, &search));
    frames.push(
        json!({"type": "response.function_call_arguments.delta", "output_index": 0,
                       "item_id": "fc_1", "delta": "\"Oslo\"}"}),
    );
    frames.push(item_done(0, &call));
    frames.push(json!({"type": "response.completed",
                       "response": response("completed", &[call, search])}));
    for streamed in [false, true] {
        // Act
        let client = received(&searching(streamed, named_sse(&frames))).await;

        // Assert
        let context = format!("streamed={streamed}");
        let (blocks, stop, _) = blocks_of(&client, streamed);
        let mut blocks = with_plain_ids(blocks, &context);
        blocks.sort_by_key(|block| block["type"].to_string());
        let [used, result] = search_blocks(1, "q", &results(&[(OTHER_PAGE, OTHER_PAGE)]));
        let called = json!({"type": "tool_use", "id": "call_a", "name": "weather",
                            "input": {"city": "Oslo"}});
        assert_eq!(blocks, [used, called, result], "{context}");
        assert_eq!(stop, json!("tool_use"), "{context}");
    }
}

// ---------------------------------------------------------------------------
// Other clients of the lane
// ---------------------------------------------------------------------------

/// A Responses client gets its own search item and usage back as sent, with
/// no count beside them; a Chat client loses the item and gains the count.
#[tokio::test]
async fn other_clients_of_the_lane_get_the_count_only_where_their_usage_has_a_place() {
    let items = [
        found("ws_1", QUERY, &[PAGE]),
        text_item("msg_1", "Open.", &[]),
    ];
    for streamed in [false, true] {
        let probe = |client| {
            case(
                "search",
                client,
                request(client, streamed),
                upstream(&items, true),
                responses_provider,
            )
        };

        // Act
        let to_responses = received(&probe(Ingress::Responses)).await;
        let to_chat = received(&probe(Ingress::Chat)).await;

        // Assert
        let reply = if streamed {
            event_payloads(&to_responses).last().expect("terminal")["response"].clone()
        } else {
            serde_json::from_slice(&to_responses).expect("response")
        };
        let searched: Vec<&Value> = reply["output"]
            .as_array()
            .expect("output")
            .iter()
            .filter(|item| item["type"] == "web_search_call")
            .collect();
        assert_eq!(searched, [&items[0]], "streamed={streamed}");
        assert_eq!(
            reply["usage"],
            response("completed", &[])["usage"],
            "streamed={streamed}"
        );
        assert!(!String::from_utf8_lossy(&to_responses).contains("web_search_requests"));
        let chat = chat_reply(&to_chat, streamed);
        assert_eq!(chat.content, "Open.", "streamed={streamed}");
        assert_eq!(
            chat.usage["server_tool_use"],
            json!({"web_search_requests": 1}),
            "streamed={streamed}"
        );
    }
}

/// The usage database counts the searches of an OpenAI reply for a Messages
/// and a Responses client alike, and each proves the target can search.
#[tokio::test]
async fn the_ledger_counts_an_openai_search_whatever_the_client() {
    // Arrange
    let dir = tempfile::tempdir().expect("ledger dir");
    let path = dir.path().join("usage.db");
    let (usage, _writer) = start_writer(path.clone(), CHANNEL_CAPACITY, 0);
    let items = [
        found("ws_1", "q", &[PAGE]),
        text_item("msg_1", "Open.", &[]),
    ];
    let mut expected = Vec::new();

    // Act
    for client in ["messages", "responses"] {
        for streamed in [false, true] {
            let server = wiremock::MockServer::start().await;
            wiremock::Mock::given(wiremock::matchers::method("POST"))
                .respond_with(upstream(&items, true))
                .mount(&server)
                .await;
            let probe = searching(streamed, responses_stream());
            let router = super::zero_detection_tests::router_for(&probe, &server.uri()).await;
            let swap = Arc::new(arc_swap::ArcSwap::from_pointee(router));
            let state = AppState::for_test_with_usage(swap, usage.clone());
            let id = format!("{client}-{streamed}");
            let request_id = Some(RequestId(id.clone()));
            let resp = if client == "messages" {
                let body = Ok(Bytes::from(probe.body.to_string()));
                ingress_handle(state, json_headers(), request_id, body, AnthropicIngress).await
            } else {
                let body = Ok(Bytes::from(
                    request(Ingress::Responses, streamed).to_string(),
                ));
                ingress_handle(state, json_headers(), request_id, body, ResponsesIngress).await
            };
            to_bytes(resp.into_body(), usize::MAX).await.expect("body");
            expected.push((id, Some(r#"{"web_search_requests":1}"#.to_owned())));
        }
    }

    // Assert
    let deadline = Instant::now() + routectl_usage::test_support::WRITER_HANG_LIMIT;
    while usage.counters().persisted() < expected.len() as u64 {
        assert!(Instant::now() < deadline, "rows never landed");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let db = routectl_usage::open(path).expect("open ledger");
    let proofs = || -> i64 {
        let query = "SELECT COUNT(*) FROM capability_events
                     WHERE capability = 'web_search' AND verdict = 'verified'";
        let count = db.conn().query_row(query, [], |row| row.get(0));
        count.expect("capability events")
    };
    while proofs() < expected.len() as i64 {
        assert!(Instant::now() < deadline, "{} proofs landed", proofs());
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let rows: Vec<(String, Option<String>)> = db
        .conn()
        .prepare("SELECT request_id, server_tool_use FROM requests ORDER BY request_id")
        .expect("prepare")
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("rows");
    assert_eq!(rows, expected);
}

/// The searches of one reply: whether each found pages.
pub(super) type Searches = &'static [bool];

/// `searches` as an OpenAI reply, with a cache read on its usage.
fn openai_searches(searches: Searches) -> ResponseTemplate {
    let mut items: Vec<Value> = searches
        .iter()
        .enumerate()
        .map(|(at, found_pages)| {
            let id = format!("ws_{at}");
            if *found_pages {
                found(&id, "q", &[PAGE])
            } else {
                search_item(&id, "failed", json!({"type": "search", "query": "q"}))
            }
        })
        .collect();
    items.push(text_item("msg_1", "Done.", &[]));
    let mut frames = vec![created()];
    for (index, item) in items.iter().enumerate() {
        frames.extend(item_events(index, item));
    }
    let mut done = response("completed", &items);
    done["usage"]["input_tokens_details"] = json!({"cached_tokens": 20});
    frames.push(json!({"type": "response.completed", "response": done}));
    named_sse(&frames)
}

/// `searches` as Claude's own reply, with no count and a cache read.
pub(super) fn claude_searches(searches: Searches, streamed: bool) -> ResponseTemplate {
    let mut blocks: Vec<Value> = searches
        .iter()
        .enumerate()
        .flat_map(|(at, found_pages)| {
            let content = if *found_pages {
                json!([{"type": "web_search_result", "url": PAGE, "title": "t",
                        "encrypted_content": "e"}])
            } else {
                json!({"type": "web_search_tool_result_error", "error_code": "max_uses_exceeded"})
            };
            search_blocks(at, "q", &content)
        })
        .collect();
    for block in &mut blocks {
        for key in ["id", "tool_use_id"] {
            if let Some(place) = block.get(key).cloned() {
                block[key] = json!(format!("srvtoolu_{place}"));
            }
        }
    }
    blocks.push(text("Done."));
    let stop = ("end_turn", Value::Null);
    if !streamed {
        let mut body = messages_body(&blocks, stop);
        body["usage"]["cache_read_input_tokens"] = json!(20);
        return ResponseTemplate::new(200).set_body_json(body);
    }
    let mut frames = messages_frames(&blocks, stop);
    let end = frames
        .iter_mut()
        .find(|frame| frame["type"] == "message_delta");
    end.expect("message_delta")["usage"]["cache_read_input_tokens"] = json!(20);
    named_sse(&frames)
}

/// What the daemon learned about web search from the one reply it served. The
/// reply also reports a cache read, which is settled after the search, so once
/// that shows the search has been judged.
pub(super) async fn learned_about_search(probe: &Case) -> Vec<Verdict> {
    let (router, _, _) = serve_recording(probe).await;
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let entries = router.load().learned_capability_snapshot();
        if entries
            .iter()
            .any(|entry| entry.feature_key == PROMPT_CACHING)
        {
            let about_search = entries.into_iter().filter(|e| e.feature_key == WEB_SEARCH);
            return about_search.map(|entry| entry.verdict).collect();
        }
        assert!(Instant::now() < deadline, "the reply was never read");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// A search that failed proves nothing, whoever ran it: neither that the model
/// can search nor that it ignored a forced search. One that found pages proves
/// it can, whatever failed beside it. A stream never raises a suspicion.
#[tokio::test]
async fn only_a_search_that_ran_proves_a_target_can_search() {
    let rows: [(&str, Searches, bool); 5] = [
        ("found", &[true], true),
        ("failed", &[false], false),
        ("failed twice", &[false, false], false),
        ("failed, then found", &[false, true], true),
        ("found, then failed", &[true, false], true),
    ];
    let forced = json!({"type": "tool", "name": "web_search"});
    for streamed in [false, true] {
        for upstream in ["openai", "claude"] {
            let probe = |searches, choice: Option<&Value>| {
                let (reply, provider) = if upstream == "openai" {
                    (
                        openai_searches(searches),
                        responses_provider as fn(&str) -> _,
                    )
                } else {
                    let reply = claude_searches(searches, streamed);
                    (reply, anthropic_provider as fn(&str) -> _)
                };
                let body = search_request(choice, streamed);
                case("evidence", Ingress::Anthropic, body, reply, provider)
            };
            for (name, searches, proves) in rows {
                for choice in [None, Some(&forced)] {
                    let learned = learned_about_search(&probe(searches, choice)).await;

                    let context = format!("{upstream} {name}, {choice:?}, streamed={streamed}");
                    let want = if proves {
                        vec![Verdict::VerifiedWorking]
                    } else {
                        vec![]
                    };
                    assert_eq!(learned, want, "{context}");
                }
            }

            // Control: with no search at all, a forced one is suspected absent.
            let learned = learned_about_search(&probe(&[], Some(&forced))).await;
            let suspected = matches!(learned[..], [Verdict::LearnedBroken(FailurePhase::F3)]);
            assert_eq!(suspected, !streamed, "{upstream}: {learned:?}");
        }
    }
}

// ---------------------------------------------------------------------------
// The reply sent back as history
// ---------------------------------------------------------------------------

fn gemini_complete() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "candidates": [{"content": {"role": "model", "parts": [{"text": "ok"}]},
                        "finishReason": "STOP", "index": 0}],
        "usageMetadata": {"promptTokenCount": 3, "candidatesTokenCount": 1,
                          "totalTokenCount": 4}}))
}

/// Claude refuses a search result without its own encrypted copy, so the
/// blocks made from an OpenAI reply go back to no Claude-format upstream, and
/// no other format has a place for them. The answer around them stays, and a turn
/// that held nothing else is left out.
#[tokio::test]
async fn converted_search_blocks_sent_back_as_history_reach_no_upstream() {
    let answered = [
        found("ws_1", QUERY, &[PAGE]),
        text_item("msg_1", "Open.", &[]),
    ];
    let alone = [found("ws_1", QUERY, &[PAGE])];
    let targets = [
        "anthropic-api",
        "anthropic-api-mantle",
        "invoke",
        "converse",
    ];
    for streamed in [false, true] {
        for (items, answer) in [(&answered[..], Some("Open.")), (&alone[..], None)] {
            // Arrange
            let client = received(&searching(streamed, upstream(items, true))).await;
            let reply = blocks_of(&client, streamed).0;
            assert_eq!(
                reply[1]["type"], "web_search_tool_result",
                "a converted reply"
            );
            let history = json!([{"role": "user", "content": "first"},
                                 {"role": "assistant", "content": reply},
                                 {"role": "user", "content": "more"}]);
            let session = Session::with([
                ("anthropic-api", anthropic_complete()),
                ("anthropic-api-mantle", anthropic_complete()),
                ("invoke", anthropic_complete()),
                ("converse", converse_complete()),
                ("responses", responses_stream()),
                ("chat", chat_complete()),
                ("gemini", gemini_complete()),
            ])
            .await;

            for target in targets.into_iter().chain(["responses", "chat", "gemini"]) {
                // Act
                session.reply(target, history.clone()).await;

                // Assert
                let context = format!("{target}, answer={answer:?}, streamed={streamed}");
                let body = session.upstream_body(target).await;
                let wire = body.to_string();
                for trace in [OWN_ID, "server_tool_use", "web_search_tool_result", PAGE] {
                    assert!(!wire.contains(trace), "{context}: {trace} in {wire}");
                }
                assert!(wire.contains("first") && wire.contains("more"), "{context}");
                let turns = ["messages", "input", "contents"]
                    .iter()
                    .find_map(|key| body.get(*key))
                    .expect("turns");
                let assistant: Vec<&Value> = turns
                    .as_array()
                    .expect("list")
                    .iter()
                    .filter(|turn| turn["role"] == "assistant" || turn["role"] == "model")
                    .collect();
                assert_eq!(assistant.len(), usize::from(answer.is_some()), "{context}");
                if let Some(answer) = answer {
                    let turn = assistant[0];
                    let content = turn.get("content").or(turn.get("parts"));
                    let content = content.and_then(Value::as_array).expect("content");
                    assert_eq!(content.len(), 1, "{context}");
                    assert_eq!(content[0]["text"], answer, "{context}");
                }
            }
        }
    }
}
