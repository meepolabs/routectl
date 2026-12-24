//! The order of a Responses client's `input[]` items through the Responses
//! ingress and the openai-responses egress: every turn's reasoning, message,
//! call and unmodeled items leave in the order the client sent them, on each
//! auth surface and on every attempt of a fallback chain. Upstreams of
//! another dialect receive the folded assistant turn.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use axum::http::HeaderMap;
use routectl_cli::ingress::IngressAdapter;
use routectl_cli::ingress::openai_responses::ResponsesIngress;
use routectl_core::wire_check::{EditKind, LaneClass, Leg, WireTap, diff};
use routectl_core::{ChatRequest, Message, MessageContent, Provider, RequestProvenance, Role};
use routectl_providers::openai_responses::{
    AuthKind, OpenAiResponsesConfig, OpenAiResponsesProvider,
};
use routectl_router::{AliasValue, Config, ModelEntry, ProviderEntry, RetryPolicy, ServerConfig};
use serde_json::{Value, json};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

mod common;

const LANES: [AuthKind; 3] = [
    AuthKind::ApiKey,
    AuthKind::ChatgptOauth,
    AuthKind::BedrockMantle,
];

fn user(text: &str) -> Value {
    json!({"type": "message", "role": "user",
           "content": [{"type": "input_text", "text": text}]})
}

fn assistant(text: &str) -> Value {
    json!({"type": "message", "role": "assistant",
           "content": [{"type": "output_text", "text": text}]})
}

fn developer(text: &str) -> Value {
    json!({"type": "message", "role": "developer",
           "content": [{"type": "input_text", "text": text}]})
}

/// A signed reasoning item, which replays with its id and signature.
fn reasoning(id: &str) -> Value {
    json!({"type": "reasoning", "id": id, "encrypted_content": format!("sig-{id}"),
           "summary": [{"type": "summary_text", "text": format!("about {id}")}]})
}

/// A signed reasoning item with no id, told apart by its signature.
fn anonymous_reasoning(signature: &str) -> Value {
    json!({"type": "reasoning", "encrypted_content": signature,
           "summary": [{"type": "summary_text", "text": "a"}]})
}

/// A reasoning item with neither signature nor summary: nothing replays.
fn unreplayable_reasoning(id: &str) -> Value {
    json!({"type": "reasoning", "id": id, "summary": [],
           "content": [{"type": "reasoning_text", "text": "raw"}]})
}

/// Claude thinking as this gateway hands it to a Responses client, which no
/// Responses upstream takes back.
fn claude_reasoning() -> Value {
    json!({"type": "reasoning", "id": "th_1",
           "summary": [{"type": "summary_text", "text": "thought"}],
           "encrypted_content":
               routectl_core::reasoning_envelope::wrap("anthropic-claude-v1", None, "sig")})
}

fn call(id: &str) -> Value {
    json!({"type": "function_call", "call_id": id, "name": "lookup",
           "arguments": format!("{{\"for\":\"{id}\"}}")})
}

fn output(id: &str) -> Value {
    json!({"type": "function_call_output", "call_id": id, "output": format!("out {id}")})
}

fn custom_call(id: &str) -> Value {
    json!({"type": "custom_tool_call", "call_id": id, "name": "patch", "input": "x"})
}

fn custom_output(id: &str) -> Value {
    json!({"type": "custom_tool_call_output", "call_id": id, "output": "done"})
}

/// An unmodeled item every auth surface forwards.
fn agent_message(id: &str) -> Value {
    json!({"type": "agent_message", "id": id, "author": "a", "recipient": "b",
           "content": [{"type": "input_text", "text": "hand-off"}]})
}

fn request(input: &[Value]) -> Value {
    json!({"model": "m", "stream": false, "store": false, "input": input})
}

fn provider(auth_kind: AuthKind, cookie_jar: &Path) -> OpenAiResponsesProvider {
    let mut cfg = OpenAiResponsesConfig::new("openai-responses:test", "test-key");
    cfg.base_url = "https://example.invalid/v1".into();
    cfg.auth_kind = auth_kind;
    cfg.persist_cookie_jar = false;
    OpenAiResponsesProvider::new_with_cookie_path_for_tests(cfg, cookie_jar.to_path_buf())
}

/// The body `lane` sends for `client`, with `change` applied to the parsed
/// request as the router might, and the undeclared wire-check findings under
/// `input`, with each move that was declared there.
fn send_changed(
    client: &Value,
    lane: AuthKind,
    change: impl FnOnce(&mut ChatRequest),
) -> (Value, Vec<String>) {
    let bytes = serde_json::to_vec(client).expect("client body serializes");
    let mut req = ResponsesIngress
        .parse_request(&HeaderMap::new(), &bytes)
        .expect("responses ingress parse");
    req.routectl_internal.provenance = RequestProvenance::ResponsesIngress;
    change(&mut req);
    let tap = WireTap::admitted();
    req.routectl_internal.wire_tap = Some(tap.clone());
    let scratch = tempfile::tempdir().expect("cookie scratch");
    let sent = provider(lane, &scratch.path().join("chatgpt.json"))
        .normalize_request(&req)
        .expect("responses egress normalize");
    let contents = tap.take_request();
    let edits: Vec<_> = req
        .routectl_internal
        .declared_edits
        .iter()
        .chain(contents.edits(Leg::Request))
        .cloned()
        .collect();
    let relocated = edits
        .iter()
        .filter(|e| e.kind() == EditKind::Relocate && e.path().starts_with("/input"))
        .map(|e| format!("moved, declared {}", e.path()));
    let findings = diff(client, &sent, LaneClass::Fidelity, &edits)
        .findings
        .iter()
        .filter(|f| f.path.as_str().starts_with("/input"))
        .map(|f| format!("{} {}", f.class.label(), f.path.as_str()))
        .chain(relocated)
        .collect();
    (sent, findings)
}

fn send(client: &Value, lane: AuthKind) -> (Value, Vec<String>) {
    send_changed(client, lane, |_| {})
}

/// Each `input[]` item of `body` as its kind and what tells it apart.
fn sequence(body: &Value) -> Vec<String> {
    body["input"]
        .as_array()
        .expect("input array")
        .iter()
        .map(|item| {
            let own = match item["type"].as_str() {
                Some("message") => item.pointer("/content/0/text"),
                Some("reasoning") => item
                    .get("encrypted_content")
                    .or_else(|| item.get("summary")),
                Some("agent_message") => item.get("id"),
                Some("function_call") => item.get("arguments"),
                _ => item.get("call_id"),
            };
            let own = own.map_or_else(String::new, |v| {
                v.as_str().map_or_else(|| v.to_string(), str::to_owned)
            });
            format!("{}:{own}", item["type"].as_str().unwrap_or("?"))
        })
        .collect()
}

#[test]
fn every_item_of_a_turn_leaves_in_the_order_the_client_sent_it() {
    let rows: Vec<(&str, Vec<Value>)> = vec![
        (
            "reasoning before each call",
            vec![
                user("q"),
                reasoning("rs_1"),
                call("a"),
                reasoning("rs_2"),
                call("b"),
                output("a"),
                output("b"),
            ],
        ),
        (
            "message, reasoning, call",
            vec![
                user("q"),
                assistant("on it"),
                reasoning("rs_1"),
                call("a"),
                output("a"),
            ],
        ),
        (
            "calls before the reasoning",
            vec![
                user("q"),
                assistant("on it"),
                call("a"),
                call("b"),
                reasoning("rs_1"),
                output("a"),
                output("b"),
            ],
        ),
        (
            "reasoning items without an id",
            vec![
                user("q"),
                anonymous_reasoning("s1"),
                call("a"),
                anonymous_reasoning("s2"),
                call("b"),
                output("a"),
                output("b"),
            ],
        ),
        (
            "one reasoning id on two items",
            vec![
                user("q"),
                reasoning("rs_1"),
                call("a"),
                reasoning("rs_1"),
                call("b"),
                output("a"),
                output("b"),
            ],
        ),
        (
            "one call id on two calls",
            vec![
                user("q"),
                json!({"type": "function_call", "call_id": "a", "name": "f", "arguments": "{\"n\":1}"}),
                reasoning("rs_1"),
                json!({"type": "function_call", "call_id": "a", "name": "f", "arguments": "{\"n\":2}"}),
                output("a"),
            ],
        ),
        (
            "calls without an id",
            vec![
                user("q"),
                json!({"type": "function_call", "name": "f", "arguments": "{\"n\":1}"}),
                reasoning("rs_1"),
                json!({"type": "function_call", "name": "f", "arguments": "{\"n\":2}"}),
            ],
        ),
    ];
    for (name, input) in rows {
        for lane in LANES {
            // Arrange
            let client = request(&input);

            // Act
            let (sent, _) = send(&client, lane);

            // Assert
            assert_eq!(sequence(&sent), sequence(&client), "{name} on {lane:?}");
        }
    }
}

#[test]
fn each_reasoning_item_keeps_its_own_id_summary_and_signature() {
    // Arrange
    let items = [
        reasoning("rs_1"),
        anonymous_reasoning("s1"),
        reasoning("rs_2"),
        anonymous_reasoning("s2"),
    ];
    let mut input = vec![user("q")];
    for (n, item) in items.iter().enumerate() {
        input.extend([item.clone(), call(&format!("c{n}"))]);
    }

    for lane in LANES {
        // Act
        let (sent, _) = send(&request(&input), lane);

        // Assert
        let got: Vec<&Value> = sent["input"]
            .as_array()
            .expect("input array")
            .iter()
            .filter(|i| i["type"] == "reasoning")
            .collect();
        assert_eq!(got, items.iter().collect::<Vec<_>>(), "{lane:?}");
    }
}

/// Two turns of history holding every item kind, with members canonical
/// does not model, a namespaced call and a per-block cache breakpoint.
fn dense_client() -> Value {
    let with = |mut item: Value, members: &[(&str, Value)]| {
        for (key, value) in members {
            item[*key] = value.clone();
        }
        item
    };
    let mut second_question = user("second");
    second_question["content"][0]["prompt_cache_breakpoint"] = json!({"mode": "explicit"});
    let mut body = request(&[
        user("first"),
        assistant("looking"),
        reasoning("rs_1"),
        with(call("a"), &[("id", json!("fc_a"))]),
        custom_call("x"),
        with(
            reasoning("rs_2"),
            &[("status", json!("completed")), ("content", Value::Null)],
        ),
        with(call("b"), &[("namespace", json!("ns"))]),
        with(call("c"), &[("id", json!("fc_c"))]),
        agent_message("am_1"),
        output("b"),
        custom_output("x"),
        output("a"),
        output("c"),
        anonymous_reasoning("s1"),
        agent_message("am_2"),
        assistant("half way"),
        anonymous_reasoning("s2"),
        call("d"),
        output("d"),
        second_question,
    ]);
    body["input"][6]["name"] = json!("inside");
    body["tools"] = json!([
        {"type": "function", "name": "lookup", "parameters": {"type": "object"}},
        {"type": "namespace", "name": "ns", "tools": [
            {"type": "function", "name": "inside", "parameters": {"type": "object"}}]}
    ]);
    body
}

#[test]
fn a_dense_history_leaves_whole_and_in_order_with_nothing_undeclared() {
    for lane in LANES {
        // Arrange
        let client = dense_client();
        let expected: Vec<String> = sequence(&client)
            .into_iter()
            .filter(|item| lane != AuthKind::BedrockMantle || !item.starts_with("custom_tool_call"))
            .collect();

        // Act
        let (sent, findings) = send(&client, lane);

        // Assert
        assert_eq!(sequence(&sent), expected, "{lane:?}");
        assert!(findings.is_empty(), "{lane:?}: {findings:?}");
    }

    let (sent, _) = send(&dense_client(), AuthKind::ApiKey);
    let client = dense_client();
    for at in [3, 6, 7, 19] {
        assert_eq!(sent["input"][at], client["input"][at], "item {at}");
    }
    assert_eq!(sent["input"][5]["status"], "completed");
}

#[test]
fn an_unmodeled_item_stays_between_its_neighbors_when_an_item_before_it_does_not_ship() {
    let rows: Vec<(&str, Vec<Value>, Vec<usize>)> = vec![
        (
            "reasoning with nothing to replay",
            vec![
                user("q"),
                unreplayable_reasoning("rs_1"),
                agent_message("am_1"),
                call("a"),
                agent_message("am_2"),
                output("a"),
            ],
            vec![0, 2, 3, 4, 5],
        ),
        (
            "reasoning with no content at all",
            vec![
                user("q"),
                json!({"type": "reasoning", "id": "rs_1", "summary": []}),
                call("a"),
                agent_message("am_1"),
                output("a"),
            ],
            vec![0, 2, 3, 4],
        ),
        (
            "Claude reasoning, joined by the message after it",
            vec![
                user("q"),
                claude_reasoning(),
                assistant("on it"),
                agent_message("am_1"),
                call("a"),
                output("a"),
            ],
            vec![0, 2, 3, 4, 5],
        ),
        (
            "a developer message lifted into the instructions",
            vec![developer("rules"), agent_message("am_1"), user("q")],
            vec![1, 2],
        ),
        (
            "an empty message",
            vec![
                user("q"),
                json!({"type": "message", "role": "assistant", "content": []}),
                call("a"),
                agent_message("am_1"),
                output("a"),
            ],
            vec![0, 2, 3, 4],
        ),
    ];
    for (name, input, kept) in rows {
        for lane in LANES {
            // Arrange
            let client = request(&input);
            let all = sequence(&client);
            let expected: Vec<&String> = kept.iter().map(|&at| &all[at]).collect();

            // Act
            let (sent, findings) = send(&client, lane);

            // Assert
            let got = sequence(&sent);
            assert_eq!(
                got.iter().collect::<Vec<_>>(),
                expected,
                "{name} on {lane:?}"
            );
            assert!(
                !findings.iter().any(|f| f.starts_with("moved")),
                "{name} on {lane:?}: {findings:?}"
            );
        }
    }
}

fn answered(parts: &Value) -> Value {
    json!({"type": "message", "role": "assistant", "content": parts})
}

fn part(kind: &str, text: &str) -> Value {
    let member = if kind == "refusal" { "refusal" } else { "text" };
    json!({"type": kind, member: text})
}

/// `item` as Bedrock Mantle, which has no refusal part, is sent it: a refusal
/// as text in its place, one without text left out, and no item for a
/// message left with nothing.
fn on_mantle(mut item: Value) -> Option<Value> {
    if item["role"] != "assistant" {
        return Some(item);
    }
    let parts = item["content"].as_array().expect("parts");
    let sent: Vec<Value> = parts
        .iter()
        .filter(|p| p["refusal"] != "")
        .map(|p| match p["refusal"].as_str() {
            Some(text) => part("output_text", text),
            None => p.clone(),
        })
        .collect();
    item["content"] = json!(sent);
    (!sent.is_empty()).then_some(item)
}

#[test]
fn a_refused_message_keeps_its_place_between_the_items_around_it() {
    let refused = || part("refusal", "I cannot");
    let between = |parts: Value| {
        vec![
            user("q"),
            reasoning("rs_1"),
            answered(&parts),
            reasoning("rs_2"),
            user("next"),
        ]
    };
    let rows: Vec<(&str, Vec<Value>)> = vec![
        ("refusal alone", between(json!([refused()]))),
        (
            "text and refusal in one message",
            between(json!([part("output_text", "partly"), refused()])),
        ),
        (
            "refusal, then a call",
            vec![
                user("q"),
                reasoning("rs_1"),
                answered(&json!([refused()])),
                reasoning("rs_2"),
                call("a"),
                output("a"),
            ],
        ),
        (
            "nothing after the refusal",
            vec![
                user("q"),
                reasoning("rs_1"),
                answered(&json!([refused()])),
                user("next"),
            ],
        ),
        (
            "two reasoning items before the refusal",
            vec![
                user("q"),
                reasoning("rs_1"),
                reasoning("rs_2"),
                answered(&json!([refused()])),
                reasoning("rs_3"),
                user("next"),
            ],
        ),
        (
            "a refusal without text",
            between(json!([part("refusal", "")])),
        ),
        (
            "text and a refusal without text",
            between(json!([part("output_text", "partly"), part("refusal", "")])),
        ),
    ];
    for (name, input) in rows {
        for lane in LANES {
            // Arrange
            let expected: Vec<Value> = if lane == AuthKind::BedrockMantle {
                input.iter().cloned().filter_map(on_mantle).collect()
            } else {
                input.clone()
            };

            // Act
            let (sent, findings) = send(&request(&input), lane);

            // Assert
            assert_eq!(sent["input"], json!(expected), "{name} on {lane:?}");
            assert!(
                !findings.iter().any(|f| f.starts_with("moved")),
                "{name} on {lane:?}: {findings:?}"
            );
        }
    }
}

/// Bedrock Mantle is sent no freeform item; the rest keeps the client's
/// order there.
#[test]
fn a_past_freeform_call_keeps_its_place_and_leaves_no_trace_where_it_is_left_out() {
    // Arrange
    let input = [
        user("q"),
        reasoning("rs_1"),
        custom_call("x"),
        reasoning("rs_2"),
        call("a"),
        custom_output("x"),
        output("a"),
        reasoning("rs_3"),
        custom_call("y"),
        custom_output("y"),
        assistant("done"),
        user("next"),
    ];
    let is_freeform = |item: &Value| {
        item["type"]
            .as_str()
            .is_some_and(|kind| kind.starts_with("custom_tool_call"))
    };
    for lane in LANES {
        let expected: Vec<&Value> = input
            .iter()
            .filter(|item| lane != AuthKind::BedrockMantle || !is_freeform(item))
            .collect();

        // Act
        let (sent, findings) = send(&request(&input), lane);

        // Assert
        assert_eq!(sent["input"], json!(expected), "{lane:?}");
        assert!(findings.is_empty(), "{lane:?}: {findings:?}");
    }
}

fn messages_mut(req: &mut ChatRequest) -> &mut [Message] {
    Arc::make_mut(&mut req.messages)
}

/// Requests changed between the ingress and the egress.
#[test]
fn a_request_changed_after_the_ingress_keeps_every_item_and_each_output_after_its_call() {
    type Change = fn(&mut ChatRequest);
    let input = [
        user("q"),
        assistant("on it"),
        reasoning("rs_1"),
        call("a"),
        reasoning("rs_2"),
        agent_message("am_1"),
        call("b"),
        output("a"),
        output("b"),
        user("next"),
    ];
    let rows: Vec<(&str, Change, Vec<&str>)> = vec![
        (
            "all reasoning dropped",
            |req| messages_mut(req)[1].reasoning_details.clear(),
            vec!["q", "on it", "a", "am_1", "b", "out a", "out b", "next"],
        ),
        (
            "one reasoning item dropped",
            |req| {
                messages_mut(req)[1]
                    .reasoning_details
                    .retain(|d| d.id.as_deref() != Some("rs_1"));
            },
            vec![
                "q", "on it", "a", "rs_2", "am_1", "b", "out a", "out b", "next",
            ],
        ),
        (
            "a call dropped",
            |req| {
                messages_mut(req)[1]
                    .tool_calls
                    .as_mut()
                    .expect("calls")
                    .remove(0);
            },
            vec![
                "q", "on it", "rs_1", "rs_2", "am_1", "b", "out a", "out b", "next",
            ],
        ),
        (
            "a call the client never sent",
            |req| {
                messages_mut(req)[1]
                    .tool_calls
                    .as_mut()
                    .expect("calls")
                    .push(json!({"id": "z", "type": "function",
                           "function": {"name": "f", "arguments": "z"}}));
            },
            vec![
                "q", "on it", "rs_1", "a", "rs_2", "am_1", "b", "z", "out a", "out b", "next",
            ],
        ),
        (
            "the message text removed",
            |req| messages_mut(req)[1].content = MessageContent::Null,
            vec![
                "q", "rs_1", "a", "rs_2", "am_1", "b", "out a", "out b", "next",
            ],
        ),
        (
            "a whole message removed",
            |req| {
                let mut kept = req.messages.to_vec();
                kept.pop();
                req.messages = kept.into();
            },
            vec![
                "q", "rs_1", "rs_2", "on it", "a", "am_1", "b", "out a", "out b",
            ],
        ),
        (
            "two messages swapped for others",
            |req| {
                let mut kept = req.messages.to_vec();
                kept.remove(0);
                let mut added = kept.last().expect("a last message").clone();
                added.role = Role::User;
                added.content = MessageContent::Text("added".into());
                kept.push(added);
                req.messages = kept.into();
            },
            vec![
                "rs_1", "rs_2", "on it", "a", "b", "am_1", "out a", "out b", "next", "added",
            ],
        ),
    ];
    for (name, change, expected) in rows {
        for lane in LANES {
            // Act
            let (sent, _) = send_changed(&request(&input), lane, change);

            // Assert
            assert_eq!(names(&sent), expected, "{name} on {lane:?}");
        }
    }
}

/// Each `input[]` item of `body` by its text, id or output alone.
fn names(body: &Value) -> Vec<String> {
    body["input"]
        .as_array()
        .expect("input array")
        .iter()
        .map(|item| {
            ["/content/0/text", "/output", "/call_id", "/id"]
                .iter()
                .filter(|at| item["type"] != "agent_message" || **at == "/id")
                .find_map(|at| item.pointer(at).and_then(Value::as_str))
                .unwrap_or("?")
                .to_owned()
        })
        .collect()
}

#[test]
fn members_of_a_repeated_id_land_only_on_the_item_that_carried_them() {
    // Arrange: the first item of each pair carries no member of its own.
    let marked = |mut item: Value| {
        item["status"] = json!("completed");
        item
    };
    let client = request(&[
        user("q"),
        reasoning("rs_1"),
        call("a"),
        marked(reasoning("rs_1")),
        marked(call("a")),
        output("a"),
    ]);

    // Act
    let (sent, _) = send(&client, AuthKind::ApiKey);

    // Assert
    assert_eq!(sent["input"], client["input"]);
}

// ---------------------------------------------------------------------------
// Through the server
// ---------------------------------------------------------------------------

/// The raw request bodies the upstreams of `providers` received for `client`,
/// sent to an alias that walks them in order, one attempt each.
async fn upstream_bodies(client: &Value, chain: Vec<(ProviderEntry, &MockServer)>) -> Vec<String> {
    let mut providers = BTreeMap::new();
    let mut models = BTreeMap::new();
    let mut steps = Vec::new();
    let mut servers = Vec::new();
    for (n, (entry, server)) in chain.into_iter().enumerate() {
        providers.insert(format!("p{n}"), entry);
        models.insert(
            format!("m{n}"),
            ModelEntry::new(format!("p{n}"), "mock-model"),
        );
        steps.push(format!("m{n}"));
        servers.push(server);
    }
    let mut retry = RetryPolicy::default();
    retry.max_attempts = 1;
    let config = common::isolate_usage_db(Arc::new(Config {
        server: ServerConfig {
            host: "127.0.0.1".into(),
            port: 0,
            auth: None,
            ..Default::default()
        },
        providers,
        aliases: BTreeMap::from([("m".to_string(), AliasValue::Chain(steps))]),
        retry,
        models,
        ..Default::default()
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        routectl_cli::server::serve_on_listener(config, listener, None)
            .await
            .expect("server failed");
    });
    common::readiness::await_health(&base).await;
    let resp = reqwest::Client::new()
        .post(format!("{base}/v1/responses"))
        .json(client)
        .send()
        .await
        .expect("ingress request sends");
    assert_eq!(resp.status(), 200);
    let mut bodies = Vec::new();
    for server in servers {
        let received = server.received_requests().await.expect("requests recorded");
        assert_eq!(received.len(), 1, "each upstream is called once");
        bodies.push(String::from_utf8(received[0].body.clone()).expect("a UTF-8 body"));
    }
    bodies
}

async fn upstream(reply: ResponseTemplate) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(reply)
        .mount(&server)
        .await;
    server
}

fn responses_reply() -> ResponseTemplate {
    let completed = json!({"type": "response.completed", "response": {
        "id": "resp_1", "object": "response", "status": "completed", "model": "mock-model",
        "output": [{"type": "message", "id": "msg_1", "role": "assistant",
                    "content": [{"type": "output_text", "text": "ok"}]}],
        "usage": {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2}}});
    ResponseTemplate::new(200)
        .insert_header("content-type", "text/event-stream")
        .set_body_string(format!("data: {completed}\n\n"))
}

fn responses_entry(server: &MockServer) -> ProviderEntry {
    ProviderEntry::openai_responses(common::file_ref("test-key"))
        .with_openai_responses_base_url(server.uri())
        .with_openai_responses_auth_kind(AuthKind::ApiKey)
}

#[test]
fn the_first_attempt_and_the_fallback_both_send_the_client_order() {
    common::in_child(
        module_path!(),
        "the_first_attempt_and_the_fallback_both_send_the_client_order",
        async {
            // Arrange
            let failing = upstream(ResponseTemplate::new(500)).await;
            let serving = upstream(responses_reply()).await;
            let client = dense_client();

            // Act
            let bodies = upstream_bodies(
                &client,
                vec![
                    (responses_entry(&failing), &failing),
                    (responses_entry(&serving), &serving),
                ],
            )
            .await;

            // Assert
            for (attempt, body) in bodies.iter().enumerate() {
                let body: Value = serde_json::from_str(body).expect("a JSON body");
                assert_eq!(sequence(&body), sequence(&client), "attempt {attempt}");
            }
        },
    );
}

#[test]
fn upstreams_of_other_dialects_receive_the_folded_assistant_turn() {
    common::in_child(
        module_path!(),
        "upstreams_of_other_dialects_receive_the_folded_assistant_turn",
        async {
            // Arrange
            let anthropic = upstream(ResponseTemplate::new(500)).await;
            let chat = upstream(ResponseTemplate::new(200).set_body_json(json!({
                "id": "c1", "object": "chat.completion", "created": 0, "model": "mock-model",
                "choices": [{"index": 0, "finish_reason": "stop",
                             "message": {"role": "assistant", "content": "ok"}}],
                "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
            })))
            .await;

            // Act
            let bodies = upstream_bodies(
                &dense_client(),
                vec![
                    (
                        ProviderEntry::anthropic_api(common::file_ref("test-key"))
                            .with_base_url(anthropic.uri()),
                        &anthropic,
                    ),
                    (
                        ProviderEntry::openai_compat(chat.uri(), common::file_ref("test-key")),
                        &chat,
                    ),
                ],
            )
            .await;

            // Assert
            assert_eq!(bodies, [ANTHROPIC_BODY, CHAT_BODY]);
        },
    );
}

const ANTHROPIC_BODY: &str = concat!(
    r#"{"max_tokens":64000,"messages":[{"content":"first","role":"user"},"#,
    r#"{"content":[{"text":"looking","type":"text"},{"id":"a","input":{"for":"a"},"#,
    r#""name":"lookup","type":"tool_use"},{"id":"b","input":{"for":"b"},"name":"inside","#,
    r#""type":"tool_use"},{"id":"c","input":{"for":"c"},"name":"lookup","type":"tool_use"}],"#,
    r#""role":"assistant"},{"content":[{"content":"out b","tool_use_id":"b","#,
    r#""type":"tool_result"},{"content":"out a","tool_use_id":"a","type":"tool_result"},"#,
    r#"{"content":"out c","tool_use_id":"c","type":"tool_result"}],"role":"user"},"#,
    r#"{"content":[{"text":"","type":"text"}],"role":"assistant"},"#,
    r#"{"content":[{"text":"half way","type":"text"},{"id":"d","input":{"for":"d"},"#,
    r#""name":"lookup","type":"tool_use"}],"role":"assistant"},{"content":[{"content":"out d","#,
    r#""tool_use_id":"d","type":"tool_result"}],"role":"user"},{"content":"second","#,
    r#""role":"user"}],"model":"mock-model","tools":[{"input_schema":{"type":"object"},"#,
    r#""name":"lookup"},{"input_schema":{"type":"object"},"name":"inside"}]}"#,
);

const CHAT_BODY: &str = concat!(
    r#"{"messages":[{"content":"first","role":"user"},{"content":"looking","#,
    r#""reasoning_details":[{"format":"openai-responses-v1","id":"rs_1","text":"about rs_1","#,
    r#""type":"reasoning.summary"},{"encrypted_content":"sig-rs_1","#,
    r#""format":"openai-responses-v1","id":"rs_1","type":"reasoning.encrypted"},"#,
    r#"{"format":"openai-responses-v1","id":"rs_2","text":"about rs_2","#,
    r#""type":"reasoning.summary"},{"encrypted_content":"sig-rs_2","#,
    r#""format":"openai-responses-v1","id":"rs_2","type":"reasoning.encrypted"}],"#,
    r#""role":"assistant","tool_calls":[{"function":{"arguments":"{\"for\":\"a\"}","#,
    r#""name":"lookup"},"id":"a","type":"function"},{"function":{"arguments":"{\"for\":\"b\"}","#,
    r#""name":"inside"},"id":"b","type":"function"},{"function":{"arguments":"{\"for\":\"c\"}","#,
    r#""name":"lookup"},"id":"c","type":"function"}]},{"content":"out b","role":"tool","#,
    r#""tool_call_id":"b"},{"content":"out a","role":"tool","tool_call_id":"a"},"#,
    r#"{"content":"out c","role":"tool","tool_call_id":"c"},{"content":null,"#,
    r#""reasoning_details":[{"format":"openai-responses-v1","text":"a","#,
    r#""type":"reasoning.summary"},{"encrypted_content":"s1","format":"openai-responses-v1","#,
    r#""type":"reasoning.encrypted"}],"role":"assistant"},{"content":"half way","#,
    r#""reasoning_details":[{"format":"openai-responses-v1","text":"a","#,
    r#""type":"reasoning.summary"},{"encrypted_content":"s2","format":"openai-responses-v1","#,
    r#""type":"reasoning.encrypted"}],"role":"assistant","#,
    r#""tool_calls":[{"function":{"arguments":"{\"for\":\"d\"}","name":"lookup"},"id":"d","#,
    r#""type":"function"}]},{"content":"out d","role":"tool","tool_call_id":"d"},"#,
    r#"{"content":"second","role":"user"}],"model":"mock-model","stream":false,"#,
    r#""tools":[{"function":{"name":"lookup","parameters":{"type":"object"}},"#,
    r#""type":"function"},{"function":{"name":"inside","parameters":{"type":"object"}},"#,
    r#""type":"function"}]}"#,
);
