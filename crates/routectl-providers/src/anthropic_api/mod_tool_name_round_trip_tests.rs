//! Tool names across one whole cloak-lane call: the stub upstream picks a
//! tool by its description and calls it by the name it was sent, and the
//! client must receive the name it declared that tool under.

use futures::StreamExt as _;
use routectl_core::{ContentPart, KnownContentPart, MessageContent, Provider, ToolDef};
use serde_json::{Value, json};
use wiremock::matchers::{method, path as wm_path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

use super::wire_tap_tests::cloak_lane_provider;
use super::*;

/// The marker the stub looks for to decide which declared tool to call.
const PICKED: &str = "call this one";

/// The wire name of the tool marked [`PICKED`], or of the bash builtin, which
/// has no description to mark.
fn picked_name(sent: &Value) -> &str {
    sent["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .find(|tool| tool["description"] == PICKED || tool["type"] == "bash_20250124")
        .and_then(|tool| tool["name"].as_str())
        .expect("the picked tool was sent with a name")
}

/// Answers with a call to the picked tool under its wire name.
struct CallsPickedTool {
    stream: bool,
}

impl Respond for CallsPickedTool {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let sent: Value = serde_json::from_slice(&request.body).expect("JSON body");
        let name = picked_name(&sent);
        if !self.stream {
            return ResponseTemplate::new(200).set_body_json(json!({
                "id": "msg_t", "type": "message", "role": "assistant", "model": "claude-x",
                "content": [{"type": "tool_use", "id": "toolu_1", "name": name, "input": {}}],
                "stop_reason": "tool_use", "stop_sequence": null,
                "usage": {"input_tokens": 3, "output_tokens": 1},
            }));
        }
        let events = [
            json!({"type": "message_start", "message": {
                "id": "msg_t", "type": "message", "role": "assistant", "content": [],
                "model": "claude-x", "stop_reason": null, "stop_sequence": null,
                "usage": {"input_tokens": 3, "output_tokens": 0},
            }}),
            json!({"type": "content_block_start", "index": 0, "content_block":
                {"type": "tool_use", "id": "toolu_1", "name": name, "input": {}}}),
            json!({"type": "content_block_delta", "index": 0, "delta":
                {"type": "input_json_delta", "partial_json": "{}"}}),
            json!({"type": "content_block_stop", "index": 0}),
            json!({"type": "message_delta", "delta":
                {"stop_reason": "tool_use", "stop_sequence": null}, "usage": {"output_tokens": 1}}),
            json!({"type": "message_stop"}),
        ];
        let body: String = events.iter().map(|e| format!("data: {e}\n\n")).collect();
        ResponseTemplate::new(200)
            .set_body_string(body)
            .append_header("content-type", "text/event-stream")
    }
}

/// The body sent upstream and every tool name the client received.
async fn round_trip(tools: &[Value], called: &str, stream: bool) -> (Value, Vec<String>) {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(wm_path("/v1/messages"))
        .respond_with(CallsPickedTool { stream })
        .mount(&server)
        .await;
    let provider = cloak_lane_provider(&server);
    let mut req: ChatRequest = serde_json::from_value(json!({
        "model": "claude-x",
        "max_tokens": 64,
        "messages": [
            {"role": "user", "content": "hi"},
            {"role": "assistant", "content": [
                {"type": "tool_use", "id": "toolu_0", "name": called, "input": {}}]},
            {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "toolu_0", "content": "done"}]},
        ],
        "tool_choice": {"type": "tool", "name": called},
    }))
    .expect("request parses");
    req.tools = Some(
        tools
            .iter()
            .map(|tool| serde_json::from_value::<ToolDef>(tool.clone()).expect("tool parses"))
            .collect(),
    );
    req.stream = stream.then_some(true);

    let names = if stream {
        let mut chunks = provider.stream(req).await.expect("stream opens");
        let mut names = Vec::new();
        while let Some(chunk) = chunks.next().await {
            for choice in chunk.expect("chunk").choices {
                names.extend(call_names(choice.delta.tool_calls.as_deref()));
            }
        }
        names
    } else {
        let resp = provider.complete(req).await.expect("completes");
        let message = &resp.choices[0].message;
        let mut names = call_names(message.tool_calls.as_deref());
        if let MessageContent::Parts(parts) = &message.content {
            names.extend(parts.iter().filter_map(|part| match part {
                ContentPart::Known(KnownContentPart::ToolUse { name, .. }) => Some(name.clone()),
                _ => None,
            }));
        }
        names
    };
    let sent = server.received_requests().await.expect("recording is on");
    assert_eq!(sent.len(), 1, "exactly one upstream call");
    (
        serde_json::from_slice(&sent[0].body).expect("JSON body"),
        names,
    )
}

fn call_names(calls: Option<&[Value]>) -> Vec<String> {
    calls
        .unwrap_or_default()
        .iter()
        .filter_map(|call| call.pointer("/function/name")?.as_str())
        .map(str::to_string)
        .collect()
}

fn tool(name: &str, description: &str) -> Value {
    json!({"name": name, "description": description, "input_schema": {"type": "object"}})
}

fn custom(name: &str, description: &str) -> Value {
    let mut tool = tool(name, description);
    tool["type"] = json!("custom");
    tool
}

#[tokio::test]
async fn a_called_tool_reaches_the_client_under_the_name_it_declared() {
    let bash = json!({"type": "bash_20250124", "name": "bash"});
    let long = "a".repeat(124);
    let long_single = format!("mcp_{long}");
    let rows: [(&str, Vec<Value>, &str); 11] = [
        ("lone bare name", vec![tool("foo", PICKED)], "foo"),
        (
            "second of two names with one form",
            vec![tool("mcp_foo", "other"), tool("foo", PICKED)],
            "foo",
        ),
        (
            "first of two names with one form",
            vec![tool("mcp_foo", PICKED), tool("foo", "other")],
            "mcp_foo",
        ),
        (
            "second of two, declared the other way round",
            vec![tool("foo", "other"), tool("mcp_foo", PICKED)],
            "mcp_foo",
        ),
        (
            "bare name whose form is itself declared",
            vec![tool("foo", PICKED), tool("mcp__foo", "other")],
            "foo",
        ),
        (
            "colliding name beside one that is a numbered form",
            vec![
                tool("foo", "other"),
                tool("mcp_foo", PICKED),
                tool("foo_2", "other"),
            ],
            "mcp_foo",
        ),
        ("typed custom", vec![custom("foo", PICKED)], "foo"),
        (
            "typed custom beside an untyped name with its form",
            vec![tool("mcp_foo", "other"), custom("foo", PICKED)],
            "foo",
        ),
        ("long name", vec![tool(&long, PICKED)], &long),
        (
            "second of two long names with one form",
            vec![tool(&long, "other"), tool(&long_single, PICKED)],
            &long_single,
        ),
        ("builtin", vec![bash], "bash"),
    ];
    let mut wrong = Vec::new();
    for (row, tools, called) in rows {
        for stream in [false, true] {
            let (sent, received) = round_trip(&tools, called, stream).await;

            let wire: Vec<&str> = sent["tools"]
                .as_array()
                .expect("tools array")
                .iter()
                .map(|tool| tool["name"].as_str().expect("name"))
                .collect();
            let distinct: std::collections::HashSet<_> = wire.iter().collect();
            if distinct.len() != wire.len() {
                wrong.push(format!(
                    "{row} stream={stream}: tools share a name: {wire:?}"
                ));
            }
            if called != "bash" && wire.iter().any(|name| !name.starts_with("mcp__")) {
                wrong.push(format!(
                    "{row} stream={stream}: no prefix on one of {wire:?}"
                ));
            }
            if wire.iter().any(|name| name.len() > 128) {
                wrong.push(format!("{row} stream={stream}: over the limit: {wire:?}"));
            }
            if received.is_empty() || received.iter().any(|name| name != called) {
                wrong.push(format!(
                    "{row} stream={stream}: client received {received:?}"
                ));
            }
            let declared = picked_name(&sent);
            for (surface, pointer) in [
                ("choice", "/tool_choice/name"),
                ("history", "/messages/1/content/0/name"),
            ] {
                let name = sent.pointer(pointer).and_then(Value::as_str);
                if name != Some(declared) {
                    wrong.push(format!(
                        "{row} stream={stream}: {surface} names {name:?}, declared {declared:?}"
                    ));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// On the Claude login the client's functions are renamed and, alone, sorted.
/// Beside a converted search they keep the client's order, and the search and
/// the choice that forces it keep the name Claude requires.
#[tokio::test]
async fn a_converted_search_keeps_its_name_and_the_clients_tool_order() {
    let server = MockServer::start().await;
    let provider = cloak_lane_provider(&server);
    let function = |name: &str| json!({"name": name, "input_schema": {"type": "object"}});
    let search = json!({"type": "web_search"});
    let rows = [
        (
            vec![function("zebra"), function("alpha")],
            vec!["mcp__alpha", "mcp__zebra"],
        ),
        (
            vec![function("zebra"), function("alpha"), search],
            vec!["mcp__zebra", "mcp__alpha", "web_search"],
        ),
    ];
    for (tools, expected) in rows {
        let mut req: ChatRequest = serde_json::from_value(json!({
            "model": "claude-x", "max_tokens": 64, "tools": tools,
            "messages": [{"role": "user", "content": "hi"}],
            "tool_choice": {"type": "web_search"},
        }))
        .expect("request parses");
        req.routectl_internal.provenance = routectl_core::RequestProvenance::ResponsesIngress;
        let mut body = provider.normalize_request(&req).expect("body assembles");

        provider.cloak_body(&mut body, &req, None).expect("cloaks");

        let sent = body["tools"].as_array().expect("tools").iter();
        let names: Vec<&str> = sent.filter_map(|tool| tool["name"].as_str()).collect();
        assert_eq!(names, expected);
        if expected.len() == 3 {
            assert_eq!(
                body["tool_choice"],
                json!({"type": "tool", "name": "web_search"})
            );
        }
    }
}
