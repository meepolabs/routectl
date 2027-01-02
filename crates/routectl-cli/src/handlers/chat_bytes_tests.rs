//! The bytes of a Chat client's traffic that no web search conversion may
//! change: what a Chat target is sent for a request with
//! `web_search_options`, and what a client that did not send the option gets
//! of a reply that searched, whole and streamed. Every request runs through
//! the real `ingress_handle`. Upstreams are loopback mocks; no test leaves
//! the host.
//!
//! The recording is synthetic. To make it again, run this test with
//! `INSTA_UPDATE=always` on a revision whose bytes are known to be right, and
//! never on the change under test. Minted ids and times are replaced by a
//! fixed text.

use std::collections::BTreeMap;

use serde_json::{Value, json};
use wiremock::ResponseTemplate;

use super::codex_search_e2e_tests::{PAGE, found, text, upstream, used};
use super::reply_content_e2e_tests::named_sse;
use super::zero_detection_tests::{
    ALIAS, Case, Ingress, UPSTREAM, anthropic_provider, case, chat_complete, chat_provider,
    responses_provider, serve_recording,
};

fn asking(more: &Value, streamed: bool) -> Value {
    let mut body = json!({"model": ALIAS, "max_tokens": 64, "stream": streamed,
        "messages": [{"role": "user", "content": "caf\u{e9} hours?"}]});
    for (key, value) in more.as_object().expect("members") {
        body[key] = value.clone();
    }
    body
}

fn function() -> Value {
    json!({"type": "function", "function": {"name": "look", "parameters": {"type": "object"}}})
}

fn to_a_chat_target() -> Vec<(String, Case)> {
    let full = json!({"search_context_size": "low", "user_location": {"type": "approximate",
        "approximate": {"city": "Z\u{fc}rich", "country": "CH", "region": null}}});
    let options = [
        ("empty", json!({})),
        ("full", full),
        ("an unknown member", json!({"depth": 3})),
        ("null", Value::Null),
        ("a string", json!("high")),
        ("a list", json!([])),
    ];
    let besides = [
        ("alone", json!({})),
        ("empty tools", json!({"tools": []})),
        ("a function", json!({"tools": [function()]})),
        (
            "a required call",
            json!({"tools": [function()], "tool_choice": "required"}),
        ),
        ("a choice of nothing", json!({"tool_choice": "required"})),
        ("auto of nothing", json!({"tool_choice": "auto"})),
        (
            "one call at a time",
            json!({"tools": [function()], "tool_choice": "auto", "parallel_tool_calls": false}),
        ),
        (
            "one call at a time of nothing",
            json!({"parallel_tool_calls": false}),
        ),
        (
            "a freeform tool",
            json!({"tools": [{"type": "custom", "custom": {"name": "sh"}}]}),
        ),
        (
            "a search tool of its own",
            json!({"tools": [function(), {"type": "web_search"}]}),
        ),
    ];
    let mut cases = Vec::new();
    for (option, value) in &options {
        for (beside, more) in &besides {
            let mut body = asking(more, false);
            body["web_search_options"] = value.clone();
            let name = format!("Chat target, {option}, {beside}");
            let probe = case(&name, Ingress::Chat, body, chat_complete(), chat_provider);
            cases.push((name, probe));
        }
    }
    cases
}

/// OpenAI's stream of a search and a cited answer.
fn openai_searched() -> ResponseTemplate {
    let search = json!({"type": "web_search_call", "id": "ws_1", "status": "completed",
        "action": {"type": "search", "query": "q", "sources": [{"type": "url", "url": PAGE}]}});
    let answer = json!({"type": "message", "id": "msg_1", "role": "assistant",
        "status": "completed", "content": [{"type": "output_text", "text": "Open.",
        "annotations": [{"type": "url_citation", "url": PAGE, "title": "T", "start_index": 0,
                         "end_index": 5}]}]});
    let response = |status: &str, output: Value| {
        json!({"id": "resp_1", "object": "response", "created_at": 1_700_000_000_i64,
               "status": status, "model": UPSTREAM, "output": output,
               "usage": {"input_tokens": 30, "output_tokens": 10, "total_tokens": 40}})
    };
    let mut open = answer.clone();
    open["content"] = json!([]);
    named_sse(&[
        json!({"type": "response.created", "response": response("in_progress", json!([]))}),
        json!({"type": "response.output_item.added", "output_index": 0, "item": search}),
        json!({"type": "response.output_item.done", "output_index": 0, "item": search}),
        json!({"type": "response.output_item.added", "output_index": 1, "item": open}),
        json!({"type": "response.output_text.delta", "output_index": 1, "content_index": 0,
               "item_id": "msg_1", "delta": "Open."}),
        json!({"type": "response.output_item.done", "output_index": 1, "item": answer}),
        json!({"type": "response.completed",
               "response": response("completed", json!([search, answer]))}),
    ])
}

fn without_the_option(streamed: bool) -> Vec<(String, Case)> {
    let mode = if streamed { "streamed" } else { "whole" };
    let thinking = |n: u8| json!({"type": "thinking", "thinking": format!("t{n}"), "signature": format!("sig{n}")});
    let cited = json!({"type": "text", "text": "Open.", "citations": [
        {"type": "web_search_result_location", "url": PAGE, "title": "t",
         "encrypted_index": "aW5kZXg=", "cited_text": "c"}]});
    let searched = [
        thinking(1),
        text("So: "),
        used("srvtoolu_1", "q"),
        found("srvtoolu_1", &[PAGE]),
        thinking(2),
        json!({"type": "redacted_thinking", "data": "blob"}),
        cited.clone(),
        json!({"type": "tool_use", "id": "toolu_1", "name": "look", "input": {"q": "x"}}),
    ];
    let more = json!({"tools": [function()]});
    let own = json!({"tools": [function(), {"type": "web_search"}]});
    let claude = |blocks: &[Value], stop: &str| upstream(blocks, stop, streamed);
    let rows = [
        (
            "Claude searched",
            &more,
            claude(&searched, "tool_use"),
            anthropic_provider as fn(&str) -> _,
        ),
        (
            "Claude cited",
            &more,
            claude(&[text("a "), cited], "end_turn"),
            anthropic_provider,
        ),
        (
            "OpenAI searched",
            &more,
            openai_searched(),
            responses_provider,
        ),
        (
            "a search tool of the client's own, OpenAI",
            &own,
            openai_searched(),
            responses_provider,
        ),
        (
            "a search tool of the client's own, Claude",
            &own,
            claude(&[text("a")], "end_turn"),
            anthropic_provider,
        ),
    ];
    rows.map(|(row, more, reply, provider)| {
        let name = format!("no option, {row}, {mode}");
        let probe = case(
            &name,
            Ingress::Chat,
            asking(more, streamed),
            reply,
            provider,
        );
        (name, probe)
    })
    .into()
}

/// `value` with each minted id and time replaced.
fn steady(value: &mut Value) {
    match value {
        Value::Object(members) => {
            for (key, member) in members {
                let minted = member.as_str().is_some_and(|id| id.len() == 36);
                if key == "created" || (key == "id" && minted) {
                    *member = json!("MINTED");
                }
                steady(member);
            }
        }
        Value::Array(list) => list.iter_mut().for_each(steady),
        _ => {}
    }
}

fn steady_line(line: &str) -> String {
    let (prefix, data) = line
        .strip_prefix("data: ")
        .map_or(("", line), |data| ("data: ", data));
    let Ok(mut value) = serde_json::from_str::<Value>(data) else {
        return line.to_owned();
    };
    steady(&mut value);
    format!("{prefix}{value}")
}

#[tokio::test]
async fn a_chat_target_and_a_client_without_the_option_see_no_change() {
    // Arrange
    let mut cases = to_a_chat_target();
    for streamed in [false, true] {
        cases.extend(without_the_option(streamed));
    }

    // Act
    let mut bytes = BTreeMap::new();
    for (name, probe) in &cases {
        let (_, reply, sent) = serve_recording(probe).await;
        let sent: Vec<String> = sent
            .into_iter()
            .map(|body| String::from_utf8(body).expect("UTF-8 on the wire"))
            .collect();
        let reply = String::from_utf8(reply.to_vec()).expect("UTF-8 on the wire");
        let reply: Vec<String> = reply.lines().map(steady_line).collect();
        bytes.insert(name, json!({"sent": sent, "reply": reply}));
    }

    // Assert
    insta::assert_json_snapshot!("chat_bytes", bytes);
}
