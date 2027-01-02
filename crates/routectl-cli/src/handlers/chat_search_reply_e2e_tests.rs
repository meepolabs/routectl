//! What a Chat client that sent `web_search_options` gets of a reply that
//! searched, from OpenAI and from Claude, whole and streamed: one text, its
//! sources as `annotations`, and nothing else of the search. Every request
//! runs through the real `ingress_handle`. Upstreams are loopback mocks; no
//! test leaves the host.

use serde_json::{Value, json};
use wiremock::ResponseTemplate;

use super::chat_search_e2e_tests::{Served, asking, function, served};
use super::codex_search_e2e_tests::{failed, found, frames, text, upstream_with, used};
use super::converted_search_e2e_tests::learned_about_search;
use super::reply_content_e2e_tests::{ChatReply, chat_reply, named_sse};
use super::reply_lane_content_e2e_tests::{item_added, item_done};
use super::zero_detection_tests::{
    Case, Egress, Ingress, UPSTREAM, anthropic_provider, case, event_payloads, responses_provider,
    sse_response,
};

const PAGE: &str = "https://example.com/caf\u{e9}";
const OTHER: &str = "https://example.org/b";
/// Never to reach a client, a log line or the ledger.
const SECRETS: [&str; 6] = [
    "ENCRYPTED-COPY",
    "PLANTED-INDEX",
    "PLANTED-QUOTE",
    "encrypted_content",
    "encrypted_index",
    "cited_text",
];
const UNSENT_BLOCKS: &str = "anthropic-api: dropping reply blocks the client dialect cannot carry";
/// Upstream text a log line or the ledger never names.
const UNLOGGED: [&str; 3] = [PAGE, "PLANTED-TITLE", "PLANTED-QUERY"];

fn from_page(url: &str) -> Value {
    json!({"type": "web_search_result_location", "url": url, "title": "PLANTED-TITLE",
           "encrypted_index": "PLANTED-INDEX", "cited_text": "PLANTED-QUOTE"})
}

fn cited(part: &str, urls: &[&str]) -> Value {
    let pages: Vec<Value> = urls.iter().map(|url| from_page(url)).collect();
    json!({"type": "text", "text": part, "citations": pages})
}

fn tool_use() -> Value {
    json!({"type": "tool_use", "id": "toolu_1", "name": "look", "input": {"q": "x"}})
}

/// A source as the Chat format writes it.
fn source(url: &str, title: &str, start: usize, end: usize) -> Value {
    json!({"type": "url_citation", "url_citation": {
        "url": url, "title": title, "start_index": start, "end_index": end}})
}

pub(super) fn from_claude(blocks: &[Value], stop: &str, count: u64, streamed: bool) -> Case {
    let usage = if count > 0 {
        json!({"server_tool_use": {"web_search_requests": count}})
    } else {
        json!({})
    };
    let reply = upstream_with(blocks, stop, &usage, streamed);
    claude_answering(reply, streamed)
}

fn claude_answering(reply: ResponseTemplate, streamed: bool) -> Case {
    let body = asking(&json!({}), &json!({"tools": [function("look")]}), streamed);
    case("claude", Ingress::Chat, body, reply, anthropic_provider)
}

/// The sources of a Chat reply. A streamed one sends them in one chunk that
/// holds nothing else, after the text and before the finish, with the envelope
/// of every other chunk. openai-python refuses a second list.
fn sources_of(client: &[u8], streamed: bool, context: &str) -> Vec<Value> {
    if !streamed {
        let body: Value = serde_json::from_slice(client).expect("completion");
        let message = &body["choices"][0]["message"];
        assert!(
            message["content"].is_string() || message["content"].is_null(),
            "{context}: {message}"
        );
        let Some(sources) = message.get("annotations") else {
            return Vec::new();
        };
        let sources = sources.as_array().expect("a list").clone();
        assert!(!sources.is_empty(), "{context}: an empty list");
        return sources;
    }
    let chunks = event_payloads(client);
    let mut sources = Vec::new();
    let mut chars = 0;
    let mut is_finished = false;
    for chunk in &chunks {
        for member in ["id", "created", "model", "object", "system_fingerprint"] {
            assert_eq!(chunk[member], chunks[0][member], "{context}: {member}");
        }
        assert!(
            chunk["choices"] != json!([]) || chunk["usage"].is_object(),
            "{context}: a chunk of nothing: {chunk}"
        );
        for choice in chunk["choices"].as_array().expect("choices") {
            let delta = &choice["delta"];
            if let Some(added) = delta.get("annotations") {
                assert!(!is_finished, "{context}: after the finish");
                assert!(sources.is_empty(), "{context}: a second list");
                assert_eq!(choice.get("finish_reason"), None, "{context}: {chunk}");
                assert_eq!(
                    delta.as_object().expect("delta").len(),
                    1,
                    "{context}: {chunk}"
                );
                for source in added.as_array().expect("a list") {
                    let end = source["url_citation"]["end_index"].as_u64().expect("end");
                    assert!(end <= chars, "{context}: before its text");
                    sources.push(source.clone());
                }
            }
            let part = delta["content"].as_str().unwrap_or_default();
            chars += part.chars().count() as u64;
            is_finished |= choice["finish_reason"].is_string();
        }
    }
    assert!(is_finished, "{context}: no finish");
    sources
}

fn assert_no_secret(served: &Served, context: &str) {
    let client = String::from_utf8_lossy(&served.client);
    for secret in SECRETS {
        assert!(
            !client.contains(secret),
            "{context}: the client got {secret}"
        );
    }
    for mark in [
        "server_tool_use\"",
        "web_search_tool_result",
        "web_search_call",
    ] {
        let blocks = client.matches(mark).count();
        let counts = client
            .matches("\"server_tool_use\":{\"web_search_requests\"")
            .count();
        let expected = if mark.starts_with("server") {
            counts
        } else {
            0
        };
        assert_eq!(blocks, expected, "{context}: the client got {mark}");
    }
    let logged: Vec<String> = served
        .events
        .iter()
        .filter(|event| event.level < tracing::Level::TRACE)
        .map(|event| format!("{event:?}"))
        .collect();
    for text in SECRETS.iter().chain(&UNLOGGED) {
        let named = logged.iter().find(|line| line.contains(text));
        assert_eq!(named, None, "{context}: logged {text}");
        assert!(
            !served.row.contains(text),
            "{context}: the ledger has {text}"
        );
    }
}

// ---------------------------------------------------------------------------
// Claude
// ---------------------------------------------------------------------------

struct Row {
    name: &'static str,
    blocks: Vec<Value>,
    stop: &'static str,
    content: &'static str,
    sources: Vec<Value>,
    losses: &'static [&'static str],
}

fn claude_rows() -> Vec<Row> {
    let ran = |id: &str| [used(id, "PLANTED-QUERY"), found(id, &[PAGE])];
    let [asked, result] = ran("srvtoolu_1");
    let title = "PLANTED-TITLE";
    let of_document = json!({"type": "char_location", "cited_text": "PLANTED-QUOTE",
        "document_index": 0, "document_title": "d", "start_char_index": 0, "end_char_index": 1});
    let mixed = json!({"type": "text", "text": "b", "citations": [of_document, from_page(PAGE)]});
    let untitled = json!({"type": "text", "text": "b", "citations": [
        {"type": "web_search_result_location", "url": OTHER, "title": null}]});
    let code = [
        json!({"type": "server_tool_use", "id": "srvtoolu_9", "name": "code_execution",
               "input": {"code": "1"}}),
        json!({"type": "code_execution_tool_result", "tool_use_id": "srvtoolu_9",
               "content": {"type": "code_execution_result", "stdout": "1"}}),
    ];
    let citation_lost: &[&str] = &["anthropic/citation_unrepresentable"];
    vec![
        Row {
            name: "found, over several text blocks with every width of character",
            blocks: vec![
                text("\u{1f600}\u{e9} "),
                asked.clone(),
                result.clone(),
                text("\u{6771}\u{4eac}: "),
                cited("e\u{301}\u{1f600}", &[PAGE, OTHER]),
                text(" and "),
                cited("b", &[PAGE]),
                text("."),
            ],
            stop: "end_turn",
            content: "\u{1f600}\u{e9} \u{6771}\u{4eac}: e\u{301}\u{1f600} and b.",
            sources: vec![
                source(PAGE, title, 7, 10),
                source(OTHER, title, 7, 10),
                source(PAGE, title, 15, 16),
            ],
            losses: &[],
        },
        Row {
            name: "found, no source named",
            blocks: vec![asked.clone(), result.clone(), text("Open.")],
            stop: "end_turn",
            content: "Open.",
            sources: vec![],
            losses: &[],
        },
        Row {
            name: "no search, no source",
            blocks: vec![text("a"), text("b")],
            stop: "end_turn",
            content: "ab",
            sources: vec![],
            losses: &[],
        },
        Row {
            name: "one text and nothing else",
            blocks: vec![text("ab")],
            stop: "end_turn",
            content: "ab",
            sources: vec![],
            losses: &[],
        },
        Row {
            name: "failed",
            blocks: vec![asked.clone(), failed("srvtoolu_1"), text("No luck.")],
            stop: "end_turn",
            content: "No luck.",
            sources: vec![],
            losses: &[],
        },
        Row {
            name: "nothing found",
            blocks: vec![asked.clone(), found("srvtoolu_1", &[]), text("Nothing.")],
            stop: "end_turn",
            content: "Nothing.",
            sources: vec![],
            losses: &[],
        },
        Row {
            name: "asked for beside a call, never run",
            blocks: vec![text("Hm."), asked.clone(), tool_use()],
            stop: "tool_use",
            content: "Hm.",
            sources: vec![],
            losses: &[],
        },
        Row {
            name: "paused with a search open",
            blocks: vec![
                asked.clone(),
                result.clone(),
                cited("So far", &[PAGE]),
                used("srvtoolu_2", "PLANTED-QUERY"),
            ],
            stop: "pause_turn",
            content: "So far",
            sources: vec![source(PAGE, title, 0, 6)],
            losses: &[],
        },
        Row {
            name: "a search alone",
            blocks: vec![asked.clone(), result.clone()],
            stop: "pause_turn",
            content: "",
            sources: vec![],
            losses: &[],
        },
        Row {
            name: "beside a call",
            blocks: vec![
                asked.clone(),
                result.clone(),
                cited("b", &[PAGE]),
                tool_use(),
            ],
            stop: "tool_use",
            content: "b",
            sources: vec![source(PAGE, title, 0, 1)],
            losses: &[],
        },
        Row {
            name: "a page without a title",
            blocks: vec![text("a"), untitled],
            stop: "end_turn",
            content: "ab",
            sources: vec![source(OTHER, OTHER, 1, 2)],
            losses: &[],
        },
        Row {
            name: "a citation of a document",
            blocks: vec![text("a"), mixed],
            stop: "end_turn",
            content: "ab",
            sources: vec![source(PAGE, title, 1, 2)],
            losses: citation_lost,
        },
        Row {
            name: "another server tool",
            blocks: [&code[..], &[asked, result, text("Open.")]].concat(),
            stop: "end_turn",
            content: "Open.",
            sources: vec![],
            losses: &["anthropic/output_item_unrepresentable"],
        },
    ]
}

/// The text of a Claude reply is one string, its page citations are sources
/// over that string, and no search shows.
#[tokio::test]
async fn a_claude_search_reaches_a_chat_client_as_text_with_sources() {
    for row in claude_rows() {
        for streamed in [false, true] {
            // Arrange
            let has_search = row
                .blocks
                .iter()
                .any(|b| b["type"] == "web_search_tool_result");
            let probe = from_claude(&row.blocks, row.stop, u64::from(has_search), streamed);

            // Act
            let served = served(&probe).await;

            // Assert
            let context = format!("{}, streamed={streamed}", row.name);
            assert_eq!(
                sources_of(&served.client, streamed, &context),
                row.sources,
                "{context}"
            );
            let reply: ChatReply = chat_reply(&served.client, streamed);
            assert_eq!(reply.content, row.content, "{context}");
            let is_call = row.stop == "tool_use";
            assert_eq!(reply.calls.len(), usize::from(is_call), "{context}");
            assert_eq!(
                reply.finish,
                if is_call { "tool_calls" } else { "stop" },
                "{context}"
            );
            assert_eq!(served.losses, row.losses, "{context}");
            let is_warned = row
                .losses
                .contains(&"anthropic/output_item_unrepresentable");
            let expected = [UNSENT_BLOCKS].repeat(usize::from(is_warned));
            assert_eq!(served.warnings(), expected, "{context}");
            let count = has_search.then(|| json!({"web_search_requests": 1}));
            assert_eq!(
                reply.usage.get("server_tool_use"),
                count.as_ref(),
                "{context}"
            );
            assert_eq!(served.searches, count.map(|c| c.to_string()), "{context}");
            assert_no_secret(&served, &context);
        }
    }
}

/// A text block whose stop never came still names its sources before the
/// finish, a reply that names no finish has them at its end, and a stream cut
/// in a search shows nothing of that search.
#[tokio::test]
async fn a_claude_stream_with_a_missing_stop_or_end_keeps_the_order() {
    let blocks = [
        used("srvtoolu_1", "q"),
        found("srvtoolu_1", &[PAGE]),
        cited("a", &[PAGE]),
        cited("b", &[OTHER]),
    ];
    let all = frames(&blocks, "end_turn");
    let expected = [
        source(PAGE, "PLANTED-TITLE", 0, 1),
        source(OTHER, "PLANTED-TITLE", 1, 2),
    ];
    for unstopped in [2, 3] {
        let is_its_stop = |f: &&Value| f["type"] == "content_block_stop" && f["index"] == unstopped;
        let broken: Vec<Value> = all.iter().filter(|f| !is_its_stop(f)).cloned().collect();

        let served = served(&claude_answering(named_sse(&broken), true)).await;

        let context = format!("block {unstopped} never stopped");
        assert_eq!(
            sources_of(&served.client, true, &context),
            expected,
            "{context}"
        );
        assert_eq!(chat_reply(&served.client, true).content, "ab", "{context}");
    }

    let mut unfinished = all.clone();
    for frame in &mut unfinished {
        if frame["type"] == "message_delta" {
            frame["delta"]["stop_reason"] = Value::Null;
        }
    }
    let unnamed = served(&claude_answering(named_sse(&unfinished), true)).await;
    let chunks = event_payloads(&unnamed.client);
    let last = chunks.last().expect("a chunk");
    assert_eq!(
        last["choices"][0]["delta"],
        json!({"annotations": expected})
    );
    assert!(unnamed.client.ends_with(b"data: [DONE]\n\n"));

    let searching = [
        cited("a", &[PAGE]),
        used("srvtoolu_1", "q"),
        found("srvtoolu_1", &[PAGE]),
    ];
    let all = frames(&searching, "end_turn");
    let in_search = all.iter().position(|f| f["index"] == 2);
    let cut = named_sse(&all[..in_search.expect("the result")]);
    let served = served(&claude_answering(cut, true)).await;

    let client = String::from_utf8_lossy(&served.client);
    assert!(client.contains("\"error\""), "{client}");
    let before_it = json!([source(PAGE, "PLANTED-TITLE", 0, 1)]).to_string();
    assert_eq!(client.matches("annotations").count(), 1, "{client}");
    assert!(client.contains(&before_it), "{client}");
    assert_no_secret(&served, "cut");
}

/// A search that ran proves the target can search, by the count or by its
/// result. One that failed or never ran proves nothing.
#[tokio::test]
async fn only_a_claude_search_that_ran_proves_the_target_can_search() {
    let asked = used("srvtoolu_1", "q");
    let rows = [
        (
            "found",
            vec![asked.clone(), found("srvtoolu_1", &[PAGE]), text("a")],
            true,
        ),
        (
            "failed",
            vec![asked.clone(), failed("srvtoolu_1"), text("a")],
            false,
        ),
        ("not run", vec![asked, text("a")], false),
    ];
    for (row, blocks, proves) in rows {
        for streamed in [false, true] {
            let usage = json!({"cache_read_input_tokens": 20});
            let reply = upstream_with(&blocks, "end_turn", &usage, streamed);

            let learned = learned_about_search(&claude_answering(reply, streamed)).await;

            assert_eq!(
                learned.len(),
                usize::from(proves),
                "{row}, streamed={streamed}"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// OpenAI
// ---------------------------------------------------------------------------

fn searched(id: &str, status: &str) -> Value {
    json!({"type": "web_search_call", "id": id, "status": status,
           "action": {"type": "search", "query": "PLANTED-QUERY"}})
}

fn part(text: &str, annotations: Value) -> Value {
    json!({"type": "output_text", "text": text, "annotations": annotations, "logprobs": []})
}

fn message(id: &str, parts: &[Value]) -> Value {
    json!({"type": "message", "id": id, "role": "assistant", "status": "completed",
           "content": parts})
}

fn citing(url: &str, start: i64, end: i64) -> Value {
    json!({"type": "url_citation", "url": url, "title": "PLANTED-TITLE", "start_index": start,
           "end_index": end, "extra": "x"})
}

fn call() -> Value {
    json!({"type": "function_call", "id": "fc_1", "call_id": "toolu_1", "name": "look",
           "arguments": "{\"q\":\"x\"}", "status": "completed"})
}

fn response(status: &str, output: &[Value]) -> Value {
    json!({"id": "resp_1", "object": "response", "created_at": 1_700_000_000_i64,
           "status": status, "model": UPSTREAM, "output": output,
           "usage": {"input_tokens": 30, "output_tokens": 10, "total_tokens": 40}})
}

/// OpenAI's stream of `items`; this target is always asked to stream. The ids
/// in `unfinished` get no done event, and the last event lists the items only
/// when `listed`.
fn openai_reply(items: &[Value], unfinished: &[&str], listed: bool) -> ResponseTemplate {
    let mut frames =
        vec![json!({"type": "response.created", "response": response("in_progress", &[])})];
    for (index, item) in items.iter().enumerate() {
        let mut open = item.clone();
        open["status"] = json!("in_progress");
        if item["type"] == "message" {
            open["content"] = json!([]);
        }
        frames.push(item_added(index, open));
        for (at, part) in item["content"].as_array().into_iter().flatten().enumerate() {
            // Split between characters, so a delta holds a part of the text.
            let whole = part["text"].as_str().unwrap_or_default();
            let (head, tail) = whole.split_at(whole.floor_char_boundary(whole.len() / 2));
            for delta in <[&str; 2]>::from((head, tail)) {
                frames.push(
                    json!({"type": "response.output_text.delta", "output_index": index,
                    "content_index": at, "item_id": item["id"], "delta": delta}),
                );
            }
            for (n, entry) in part["annotations"]
                .as_array()
                .into_iter()
                .flatten()
                .enumerate()
            {
                frames.push(json!({"type": "response.output_text.annotation.added",
                    "output_index": index, "content_index": at, "annotation_index": n,
                    "item_id": item["id"], "annotation": entry}));
            }
        }
        if !unfinished.contains(&item["id"].as_str().unwrap_or_default()) {
            frames.push(item_done(index, item));
        }
    }
    let output = if listed { items } else { &[] };
    frames.push(json!({"type": "response.completed", "response": response("completed", output)}));
    named_sse(&frames)
}

fn from_openai(reply: ResponseTemplate, login: Egress, streamed: bool) -> Case {
    let body = asking(&json!({}), &json!({"tools": [function("look")]}), streamed);
    let mut probe = case("openai", Ingress::Chat, body, reply, responses_provider);
    probe.egress = login;
    probe
}

/// The sources of an OpenAI reply move to their place in the one text a Chat
/// client gets of its parts and messages, counted in characters.
#[tokio::test]
async fn an_openai_search_reaches_a_chat_client_as_text_with_sources() {
    let title = "PLANTED-TITLE";
    let ran = || searched("ws_1", "completed");
    let lost: &[&str] = &["openai-responses/citation_unrepresentable"];
    let opened = json!({"type": "web_search_call", "id": "ws_2", "status": "completed",
                        "action": {"type": "open_page", "url": PAGE}});
    let file = json!({"type": "file_citation", "file_id": "f", "index": 0});
    // (row, items, text, sources, losses, searches)
    let rows = vec![
        (
            "several messages and parts with every width of character",
            vec![
                message("m1", &[part("\u{1f600}\u{e9} ", json!([]))]),
                ran(),
                message(
                    "m2",
                    &[
                        part("\u{6771}\u{1f600}b ", json!([citing(PAGE, 1, 3)])),
                        part("cd", json!([citing(OTHER, 0, 1), citing(PAGE, 0, 2)])),
                    ],
                ),
            ],
            "\u{1f600}\u{e9} \u{6771}\u{1f600}b cd",
            vec![
                source(PAGE, title, 4, 6),
                source(OTHER, title, 7, 8),
                source(PAGE, title, 7, 9),
            ],
            &[][..],
            1,
        ),
        (
            "no source",
            vec![ran(), message("m1", &[part("Open.", json!([]))])],
            "Open.",
            vec![],
            &[],
            1,
        ),
        (
            "failed, and a page opened",
            vec![
                searched("ws_1", "failed"),
                opened,
                message("m1", &[part("No.", json!([]))]),
            ],
            "No.",
            vec![],
            &[],
            0,
        ),
        (
            "beside a call",
            vec![
                ran(),
                message("m1", &[part("ab", json!([citing(PAGE, 0, 1)]))]),
                call(),
            ],
            "ab",
            vec![source(PAGE, title, 0, 1)],
            &[],
            1,
        ),
        (
            "an end past the text",
            vec![message("m1", &[part("ab", json!([citing(PAGE, 1, 9)]))])],
            "ab",
            vec![source(PAGE, title, 1, 2)],
            &[],
            0,
        ),
        (
            "no title",
            vec![message(
                "m1",
                &[part(
                    "ab",
                    json!([{"type": "url_citation", "url": PAGE,
                "start_index": 0, "end_index": 1}]),
                )],
            )],
            "ab",
            vec![source(PAGE, PAGE, 0, 1)],
            &[],
            0,
        ),
        (
            "what is no source of this text",
            vec![message(
                "m1",
                &[part(
                    "ab",
                    json!([
                        file,
                        citing(PAGE, 5, 6),
                        citing(PAGE, 1, 0),
                        citing(PAGE, 1, 1),
                        citing(PAGE, -1, 1),
                        citing(PAGE, 0, 1)
                    ]),
                )],
            )],
            "ab",
            vec![source(PAGE, title, 0, 1)],
            lost,
            0,
        ),
    ];
    let logins = [
        ("api key", Egress::Entry(responses_provider)),
        ("chatgpt login", Egress::ResponsesChatgptOauth),
    ];
    for (row, items, content, sources, losses, searches) in &rows {
        for (login, egress) in &logins {
            for listed in [true, false] {
                for streamed in [false, true] {
                    // Act
                    let reply = openai_reply(items, &[], listed);
                    let served = served(&from_openai(reply, *egress, streamed)).await;

                    // Assert
                    let context = format!("{row}, {login}, listed={listed}, streamed={streamed}");
                    let got = sources_of(&served.client, streamed, &context);
                    assert_eq!(&got, sources, "{context}");
                    let reply = chat_reply(&served.client, streamed);
                    assert_eq!(&reply.content, content, "{context}");
                    assert_eq!(
                        reply.calls.len(),
                        usize::from(items.contains(&call())),
                        "{context}"
                    );
                    assert_eq!(&served.losses, losses, "{context}");
                    assert_eq!(served.warnings(), [""; 0], "{context}");
                    let count = (*searches > 0).then(|| json!({"web_search_requests": searches}));
                    assert_eq!(
                        reply.usage.get("server_tool_use"),
                        count.as_ref(),
                        "{context}"
                    );
                    assert_eq!(served.searches, count.map(|c| c.to_string()), "{context}");
                    assert_no_secret(&served, &context);
                }
            }
        }
    }
}

/// The sources of a message whose done event never came are in the last event.
/// Text a client is not sent has none, and a text that went out in pieces
/// around another has no place for one.
#[tokio::test]
async fn openai_sources_need_a_text_the_client_was_sent_in_one_piece() {
    let items = [message("m1", &[part("ab", json!([citing(PAGE, 0, 1)]))])];
    let api_key = || Egress::Entry(responses_provider);

    let reply = openai_reply(&items, &["m1"], true);
    let undone = served(&from_openai(reply, api_key(), true)).await;

    let sources = sources_of(&undone.client, true, "no done event");
    assert_eq!(sources, [source(PAGE, "PLANTED-TITLE", 0, 1)]);
    assert_eq!(undone.losses, [""; 0]);

    let two = [
        message("m1", &[part("ab", json!([citing(PAGE, 0, 2)]))]),
        message("m2", &[part("c", json!([citing(OTHER, 0, 1)]))]),
    ];
    let delta = |index: usize, text: &str| {
        json!({"type": "response.output_text.delta", "output_index": index, "content_index": 0,
               "delta": text})
    };
    let opening = |id: &str| message(id, &[]);
    let mixed = named_sse(&[
        json!({"type": "response.created", "response": response("in_progress", &[])}),
        item_added(0, opening("m1")),
        item_added(1, opening("m2")),
        delta(0, "a"),
        delta(1, "c"),
        delta(0, "b"),
        item_done(0, &two[0]),
        item_done(1, &two[1]),
        json!({"type": "response.completed", "response": response("completed", &two)}),
    ]);
    let mixed = served(&from_openai(mixed, api_key(), true)).await;

    let sources = sources_of(&mixed.client, true, "in pieces");
    assert_eq!(sources, [source(OTHER, "PLANTED-TITLE", 1, 2)]);
    assert_eq!(mixed.losses, ["openai-responses/citation_unrepresentable"]);
}

fn text_delta(index: usize, at: usize, text: &str) -> Value {
    json!({"type": "response.output_text.delta", "output_index": index, "content_index": at,
           "delta": text})
}

/// A stream in which each `(index, deltas, finished item)` opens, sends its
/// deltas and closes, and whose last event lists `output`.
fn stream_of(items: &[(usize, &[&str], &Value)], output: &[Value]) -> Vec<Value> {
    let mut frames =
        vec![json!({"type": "response.created", "response": response("in_progress", &[])})];
    for (index, deltas, item) in items {
        let mut open = (*item).clone();
        open["status"] = json!("in_progress");
        if item["type"] == "message" {
            open["content"] = json!([]);
        }
        frames.push(item_added(*index, open));
        frames.extend(deltas.iter().map(|text| text_delta(*index, 0, text)));
        frames.push(item_done(*index, item));
    }
    frames.push(json!({"type": "response.completed", "response": response("completed", output)}));
    frames
}

fn on_api_key(reply: ResponseTemplate, streamed: bool) -> Case {
    from_openai(reply, Egress::Entry(responses_provider), streamed)
}

/// A citation stands on the text the client was sent only when the finished
/// part has that text, in its own event or in the last one.
#[tokio::test]
async fn openai_sources_need_the_text_the_client_was_sent() {
    let sent = ["a\u{e9}", "\u{1f600}"];
    let own = "a\u{e9}\u{1f600}";
    let rows = [
        ("the same", Some(own), true),
        ("as long", Some("xyz"), false),
        ("as long, one letter off", Some("a\u{ea}\u{1f600}"), false),
        ("longer", Some("a\u{e9}\u{1f600}b"), false),
        ("shorter", Some("a\u{e9}"), false),
        ("none", None, false),
    ];
    for (row, finished, is_placed) in rows {
        let mut last = part(finished.unwrap_or_default(), json!([citing(PAGE, 0, 2)]));
        if finished.is_none() {
            last.as_object_mut().expect("a part").remove("text");
        }
        let item = message("m1", &[last]);
        for in_last_event in [false, true] {
            let mut frames = stream_of(&[(0, &sent, &item)], std::slice::from_ref(&item));
            if in_last_event {
                frames.retain(|frame| frame["type"] != "response.output_item.done");
            }

            // Act
            let served = served(&on_api_key(named_sse(&frames), true)).await;

            // Assert
            let context = format!("{row}, in the last event={in_last_event}");
            let expected = is_placed.then(|| source(PAGE, "PLANTED-TITLE", 0, 2));
            let got = sources_of(&served.client, true, &context);
            assert_eq!(got, Vec::from_iter(expected), "{context}");
            let losses: &[&str] = if is_placed { &[] } else { &[SOURCE_LOST] };
            assert_eq!(served.losses, losses, "{context}");
            assert_eq!(chat_reply(&served.client, true).content, own, "{context}");
        }
    }
}

const SOURCE_LOST: &str = "openai-responses/citation_unrepresentable";

/// Two items at one index each keep the sources of their own text, and a
/// repeat of an item that names more than it did is a counted loss.
#[tokio::test]
async fn items_that_share_an_index_lose_no_source_unseen() {
    let cited =
        |id: &str, text: &str, url: &str| message(id, &[part(text, json!([citing(url, 0, 1)]))]);
    let thought = json!({"type": "reasoning", "id": "rs_1", "summary": []});
    let (one, two) = (cited("m1", "a", PAGE), cited("m2", "b", OTHER));
    let bare = message("m1", &[part("a", json!([]))]);
    let title = "PLANTED-TITLE";
    let rows = [
        (
            "a thought, then a message",
            stream_of(&[(0, &[], &thought), (0, &["a"], &one)], &[]),
            vec![source(PAGE, title, 0, 1)],
            &[][..],
        ),
        (
            "two messages",
            stream_of(&[(0, &["a"], &one), (0, &["b"], &two)], &[]),
            vec![source(PAGE, title, 0, 1), source(OTHER, title, 1, 2)],
            &[],
        ),
        (
            "cited in the last event alone",
            stream_of(&[(0, &["a"], &bare)], std::slice::from_ref(&one)),
            vec![],
            &[SOURCE_LOST],
        ),
        (
            "listed twice in the last event, sent once",
            stream_of(&[(0, &["a"], &one)], &[one.clone(), one.clone()]),
            vec![source(PAGE, title, 0, 1)],
            &[SOURCE_LOST],
        ),
    ];
    for (row, frames, sources, losses) in rows {
        let served = served(&on_api_key(named_sse(&frames), true)).await;

        assert_eq!(sources_of(&served.client, true, row), sources, "{row}");
        assert_eq!(served.losses, losses, "{row}");
    }
}

/// What an OpenAI reply names as sources is held to 256 KiB a text part and
/// 4 MiB a reply. One past either is left out and counted once, and the text
/// stays whole.
#[tokio::test]
async fn the_sources_of_an_openai_reply_are_limited() {
    const KIB: usize = 1024;
    let address = |bytes: usize| format!("https://example.com/{}", "a".repeat(bytes));
    let (small, big) = (address(100 * KIB), address(300 * KIB));
    let of = |parts: usize, urls: &[&str]| {
        let cited: Vec<Value> = urls.iter().map(|url| citing(url, 0, 1)).collect();
        message("m1", &vec![part("a", json!(cited)); parts])
    };
    // (row, item, sources sent, whether one is lost)
    let rows = [
        ("two in a part", of(1, &[&small, &small]), 2, false),
        (
            "a third in a part",
            of(1, &[&small, &small, &small]),
            2,
            true,
        ),
        ("one past a part", of(1, &[&big, PAGE]), 1, true),
        ("a reply near the limit", of(40, &[&small]), 40, false),
        ("a reply past it", of(60, &[&small]), 40, true),
    ];
    for (row, item, expected, is_lost) in &rows {
        for streamed in [false, true] {
            let reply = openai_reply(std::slice::from_ref(item), &[], true);

            let served = served(&on_api_key(reply, streamed)).await;

            let context = format!("{row}, streamed={streamed}");
            let sources = sources_of(&served.client, streamed, &context);
            assert_eq!(sources.len(), *expected, "{context}");
            assert!(
                json!(sources).to_string().len() <= 4 * KIB * KIB,
                "{context}"
            );
            let losses: &[&str] = if *is_lost { &[SOURCE_LOST] } else { &[] };
            assert_eq!(served.losses, losses, "{context}");
            let parts = item["content"].as_array().expect("parts").len();
            let content = chat_reply(&served.client, streamed).content;
            assert_eq!(content, "a".repeat(parts), "{context}");
        }
    }
}

/// The parts whose place is kept are limited in number. The source of one past
/// that is lost and counted, and its text is sent.
#[tokio::test]
async fn the_parts_an_openai_reply_is_followed_in_are_limited() {
    const TRACKED: usize = 4096;
    let mut parts = vec![part("a", json!([])); TRACKED + 1];
    parts[TRACKED - 1] = part("a", json!([citing(PAGE, 0, 1)]));
    for (row, at_end, losses) in [
        ("the last one kept", json!([]), &[][..]),
        ("one more", json!([citing(OTHER, 0, 1)]), &[SOURCE_LOST]),
        (
            "one more like the last",
            json!([citing(PAGE, 0, 1)]),
            &[SOURCE_LOST],
        ),
    ] {
        parts[TRACKED] = part("a", at_end);
        let item = message("m1", &parts);
        for (streamed, unfinished) in [(false, vec![]), (true, vec![]), (true, vec!["m1"])] {
            let reply = openai_reply(std::slice::from_ref(&item), &unfinished, true);

            let served = served(&on_api_key(reply, streamed)).await;

            let context = format!("{row}, streamed={streamed}, unfinished={unfinished:?}");
            let kept = [source(PAGE, "PLANTED-TITLE", TRACKED - 1, TRACKED)];
            assert_eq!(
                sources_of(&served.client, streamed, &context),
                kept,
                "{context}"
            );
            assert_eq!(served.losses, losses, "{context}");
            let content = chat_reply(&served.client, streamed).content;
            assert_eq!(content.len(), TRACKED + 1, "{context}");
        }
    }
}

/// A stream that breaks after a cited text still names its sources, once, in a
/// chunk of their own ahead of the error. With none it sends no empty chunk.
#[tokio::test]
async fn a_stream_that_breaks_names_its_sources_before_the_error() {
    for is_cited in [true, false] {
        let citations = if is_cited {
            json!([citing(PAGE, 0, 1)])
        } else {
            json!([])
        };
        let item = message("m1", &[part("a", citations)]);
        let mut openai = stream_of(&[(0, &["a"], &item)], &[]);
        openai.pop();
        let block = if is_cited {
            cited("a", &[PAGE])
        } else {
            text("a")
        };
        let mut claude = frames(&[block], "end_turn");
        claude.retain(|f| f["type"] != "message_delta" && f["type"] != "message_stop");
        let failed = json!({"type": "error", "error": {"type": "overloaded_error",
            "code": "server_error", "message": "over"}});
        let wire = |frames: &[Value]| -> String {
            let named = |f: &Value| {
                format!(
                    "event: {}\ndata: {f}\n\n",
                    f["type"].as_str().expect("a type")
                )
            };
            frames.iter().map(named).collect()
        };
        for (target, frames) in [("openai", &openai), ("claude", &claude)] {
            let endings = [
                ("cut", String::new()),
                ("malformed", "event: x\ndata: {broken\n\n".to_owned()),
                ("an error event", wire(std::slice::from_ref(&failed))),
            ];
            for (ending, tail) in endings {
                // Arrange
                let reply = sse_response(wire(frames) + &tail);
                let probe = if target == "openai" {
                    on_api_key(reply, true)
                } else {
                    claude_answering(reply, true)
                };

                // Act
                let served = served(&probe).await;

                // Assert
                let context = format!("{target}, {ending}, cited={is_cited}");
                let events = event_payloads(&served.client);
                let error = events.iter().position(|e| e["error"].is_object());
                let error = error.unwrap_or_else(|| panic!("{context}: no error"));
                assert_eq!(error, events.len() - 1, "{context}");
                let is_source = |e: &&Value| e["choices"][0]["delta"]["annotations"].is_array();
                assert_eq!(
                    events.iter().filter(is_source).count(),
                    usize::from(is_cited),
                    "{context}"
                );
                if is_cited {
                    let own = &events[error - 1];
                    let sources = json!([source(PAGE, "PLANTED-TITLE", 0, 1)]);
                    assert_eq!(own["choices"][0]["delta"], json!({"annotations": sources}));
                    for member in ["id", "created", "model", "object"] {
                        assert_eq!(own[member], events[0][member], "{context}: {member}");
                    }
                }
                let is_empty = |e: &Value| e["choices"][0]["delta"] == json!({});
                assert!(
                    !events[..error].iter().any(is_empty),
                    "{context}: an empty chunk"
                );
                let client = String::from_utf8_lossy(&served.client);
                assert_eq!(client.matches("[DONE]").count(), 1, "{context}");
            }
        }
    }
}

/// Many messages, each with the same cited text, more parts together than are
/// followed: those past the limit are lost although they look like the others,
/// also when the last event alone finishes them.
#[tokio::test]
async fn like_texts_past_the_limit_count_as_lost() {
    let two = |id: String| {
        let same = part("a", json!([citing(PAGE, 0, 1)]));
        message(&id, &[same.clone(), same])
    };
    let of = |count: usize| (0..count).map(|n| two(format!("m{n}"))).collect::<Vec<_>>();
    let (within, past) = (of(2048), of(2049));
    for (items, losses) in [(&within, &[][..]), (&past, &[SOURCE_LOST])] {
        let ids: Vec<&str> = items
            .iter()
            .map(|m| m["id"].as_str().expect("an id"))
            .collect();
        for unfinished in [&[][..], &ids] {
            let reply = openai_reply(items, unfinished, true);

            let served = served(&on_api_key(reply, true)).await;

            let context = format!("{} items, {} unfinished", items.len(), unfinished.len());
            assert_eq!(
                sources_of(&served.client, true, &context).len(),
                4096,
                "{context}"
            );
            assert_eq!(served.losses, losses, "{context}");
        }
    }
}
