//! The bytes of a web search between a client and an upstream of the same
//! format, which no conversion may change: Codex on OpenAI and Claude Code on
//! Claude, the request the upstream receives and the reply the client reads,
//! whole and streamed. Every request runs through the real `ingress_handle`.
//! Upstreams are loopback mocks; no test leaves the host.
//!
//! The recording is synthetic. To make it again, run this test with
//! `INSTA_UPDATE=always` on a revision whose bytes are known to be right, and
//! never on the change under test. Every id and time in it comes from the
//! synthetic traffic, so nothing in it differs between runs.

use std::collections::BTreeMap;

use serde_json::{Value, json};
use wiremock::ResponseTemplate;

use super::reply_content_e2e_tests::{messages_body, messages_frames, named_sse};
use super::zero_detection_tests::{
    ALIAS, Case, Ingress, UPSTREAM, anthropic_provider, case, responses_provider, serve_recording,
};

const PAGE: &str = "https://example.com/caf\u{e9}";
const QUERY: &str = "caf\u{e9} \u{6771}\u{4eac}";

fn openai_search(id: &str, status: &str, action: Value) -> Value {
    json!({"type": "web_search_call", "id": id, "status": status, "action": action})
}

fn openai_found(id: &str) -> Value {
    let action = json!({"type": "search", "query": QUERY, "queries": [QUERY],
                        "sources": [{"type": "url", "url": PAGE}]});
    openai_search(id, "completed", action)
}

fn openai_message(annotations: Value) -> Value {
    json!({"type": "message", "id": "msg_1", "role": "assistant", "status": "completed",
           "content": [{"type": "output_text", "text": "Open.", "logprobs": [],
                        "annotations": annotations}]})
}

fn openai_citation() -> Value {
    json!([{"type": "url_citation", "url": PAGE, "title": "T", "start_index": 0,
            "end_index": 5}])
}

/// OpenAI's stream of `items`; this target is always asked to stream.
fn openai_reply(items: &[Value]) -> ResponseTemplate {
    let response = |status: &str, output: Value| {
        json!({"id": "resp_1", "object": "response", "created_at": 1_700_000_000_i64,
               "status": status, "model": UPSTREAM, "output": output,
               "usage": {"input_tokens": 30, "output_tokens": 10, "total_tokens": 40}})
    };
    let mut frames = vec![json!({"type": "response.created",
                                 "response": response("in_progress", json!([]))})];
    for (index, item) in items.iter().enumerate() {
        let mut open = item.clone();
        open["status"] = json!("in_progress");
        let is_message = item["type"] == "message";
        if is_message {
            open["content"] = json!([]);
        }
        frames.push(
            json!({"type": "response.output_item.added", "output_index": index,
                           "item": open}),
        );
        if is_message {
            let part = &item["content"][0];
            let of_part = |kind: &str, member: &str, value: &Value| {
                json!({"type": kind, "output_index": index, "content_index": 0,
                       "item_id": item["id"], member: value})
            };
            frames.push(of_part(
                "response.output_text.delta",
                "delta",
                &part["text"],
            ));
            for (at, entry) in part["annotations"]
                .as_array()
                .into_iter()
                .flatten()
                .enumerate()
            {
                let kind = "response.output_text.annotation.added";
                let mut frame = of_part(kind, "annotation", entry);
                frame["annotation_index"] = json!(at);
                frames.push(frame);
            }
        }
        frames.push(
            json!({"type": "response.output_item.done", "output_index": index,
                           "item": item}),
        );
    }
    frames.push(json!({"type": "response.completed",
                       "response": response("completed", json!(items))}));
    named_sse(&frames)
}

fn codex_on_openai(row: &str, items: &[Value], streamed: bool) -> Case {
    let user = |text: &str| {
        json!({"type": "message", "role": "user",
               "content": [{"type": "input_text", "text": text}]})
    };
    let body = json!({"model": ALIAS, "stream": streamed, "store": false, "tool_choice": "auto",
        "tools": [
            {"type": "function", "name": "shell", "description": "d", "strict": false,
             "parameters": {"type": "object", "properties": {}}},
            {"type": "web_search", "external_web_access": false, "search_context_size": "low"}],
        "input": [user("first"), openai_found("ws_0"), openai_message(openai_citation()),
                  user("more")]});
    let upstream = openai_reply(items);
    case(row, Ingress::Responses, body, upstream, responses_provider)
}

fn claude_search(content: Value) -> [Value; 2] {
    [
        json!({"type": "server_tool_use", "id": "srvtoolu_1", "name": "web_search",
               "input": {"query": QUERY}}),
        json!({"type": "web_search_tool_result", "tool_use_id": "srvtoolu_1",
               "content": content}),
    ]
}

fn claude_found() -> [Value; 2] {
    claude_search(
        json!([{"type": "web_search_result", "url": PAGE, "title": "t",
                          "encrypted_content": "Y29weQ==", "page_age": null}]),
    )
}

fn claude_cited() -> Value {
    json!({"type": "text", "text": "Open.", "citations": [
        {"type": "web_search_result_location", "cited_text": "c", "url": PAGE, "title": "t",
         "encrypted_index": "aW5kZXg="}]})
}

fn claude_code_on_claude(row: &str, blocks: &[Value], streamed: bool) -> Case {
    let mut history = claude_found().to_vec();
    history.push(claude_cited());
    let body = json!({"model": ALIAS, "max_tokens": 64, "stream": streamed,
        "tools": [
            {"name": "Bash", "description": "d",
             "input_schema": {"type": "object", "properties": {}}},
            {"type": "web_search_20250305", "name": "web_search", "max_uses": 8}],
        "messages": [{"role": "user", "content": "first"},
                     {"role": "assistant", "content": history},
                     {"role": "user", "content": "more"}]});
    let stop = ("end_turn", Value::Null);
    let upstream = if streamed {
        named_sse(&messages_frames(blocks, stop))
    } else {
        ResponseTemplate::new(200).set_body_json(messages_body(blocks, stop))
    };
    case(row, Ingress::Anthropic, body, upstream, anthropic_provider)
}

#[tokio::test]
async fn a_search_between_ends_of_one_format_keeps_its_bytes() {
    // Arrange
    let plain = || openai_message(json!([]));
    let opened = json!({"type": "open_page", "url": PAGE});
    let failed = json!({"type": "search", "query": QUERY});
    let codex = [
        ("found", vec![openai_found("ws_1"), plain()]),
        (
            "failed",
            vec![openai_search("ws_1", "failed", failed), plain()],
        ),
        (
            "opened",
            vec![openai_search("ws_1", "completed", opened), plain()],
        ),
        (
            "cited",
            vec![openai_found("ws_1"), openai_message(openai_citation())],
        ),
        ("none", vec![plain()]),
    ];
    let text = json!({"type": "text", "text": "Open."});
    let error = json!({"type": "web_search_tool_result_error", "error_code": "unavailable"});
    let claude = [
        (
            "found",
            [&claude_found()[..], std::slice::from_ref(&text)].concat(),
        ),
        (
            "failed",
            [&claude_search(error)[..], std::slice::from_ref(&text)].concat(),
        ),
        ("cited", [&claude_found()[..], &[claude_cited()]].concat()),
    ];
    let mut cases = Vec::new();
    for streamed in [false, true] {
        let mode = if streamed { "streamed" } else { "whole" };
        for (row, items) in &codex {
            let name = format!("Codex on OpenAI, {row}, {mode}");
            cases.push((name, codex_on_openai(row, items, streamed)));
        }
        for (row, blocks) in &claude {
            let name = format!("Claude Code on Claude, {row}, {mode}");
            cases.push((name, claude_code_on_claude(row, blocks, streamed)));
        }
    }

    // Act
    let mut bytes = BTreeMap::new();
    for (name, probe) in &cases {
        let (_, reply, sent) = serve_recording(probe).await;
        let sent: Vec<String> = sent.into_iter().map(utf8).collect();
        bytes.insert(name, json!({"sent": sent, "reply": utf8(reply.to_vec())}));
    }

    // Assert
    insta::assert_json_snapshot!("same_format_search_bytes", bytes);
}

fn utf8(bytes: Vec<u8>) -> String {
    String::from_utf8(bytes).expect("UTF-8 on the wire")
}
