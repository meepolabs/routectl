//! A Responses client's own `tool_choice` on the body each Responses lane
//! sends: as written where the lane takes the client's format in full, left
//! out where the tool it selects is not sent.

use std::sync::Arc;

use futures::StreamExt;
use routectl_core::wire_check::{EditKind, EditSite, IngressDialect, IngressWire, Leg, WireTap};
use routectl_core::{
    ChatRequest, CustomTool, Message, MessageContent, Provider, RequestProvenance, Role,
    StaticToken, ToolDef,
};
use serde_json::{Map, Value, json};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::openai_responses::scratch_jar_test_support::provider_with_scratch_jar;
use crate::openai_responses::tools::client_body_parses;
use crate::openai_responses::{AuthKind, LANE, OpenAiResponsesConfig};
use crate::translation_drop_metrics::translation_drop_snapshot;

const FULL_FORMAT_LANES: [AuthKind; 2] = [AuthKind::ApiKey, AuthKind::ChatgptOauth];
const SHAPE_DROP: &str = "tool_choice_shape_unrepresentable";
const LABEL: &str = "private-server-label";

fn function(name: &str) -> ToolDef {
    ToolDef::Custom(CustomTool {
        name: name.into(),
        description: None,
        input_schema: json!({"type": "object"}),
        cache_control: None,
        defer_loading: None,
        strict: None,
        type_tag: None,
        extras: Map::new(),
        chat_function: None,
    })
}

fn request(provenance: RequestProvenance, tools: &[Value], choice: Value) -> ChatRequest {
    let message = Message {
        refusal: None,
        role: Role::User,
        content: MessageContent::Text("go".into()),
        reasoning: None,
        reasoning_details: Vec::new(),
        name: None,
        tool_call_id: None,
        tool_calls: None,
        extras: Map::new(),
    };
    let declared = tools.iter().cloned().map(ToolDef::Other);
    let mut req = ChatRequest {
        model: "gpt-5".into(),
        messages: vec![message].into(),
        tools: Some(std::iter::once(function("look")).chain(declared).collect()),
        tool_choice: Some(choice),
        ..Default::default()
    };
    req.routectl_internal.provenance = provenance;
    req
}

/// What one send left behind.
struct Sent {
    body: Value,
    /// Every declared edit at or under `/tool_choice`.
    choice_edits: Vec<(EditSite, String, EditKind)>,
    shape_drops: u64,
    logs: String,
}

fn shape_drops() -> u64 {
    translation_drop_snapshot()
        .into_iter()
        .find(|e| e.lane == LANE && e.drop_class == SHAPE_DROP)
        .map_or(0, |e| e.drop_count)
}

fn completed_sse() -> String {
    let reply = json!({
        "id": "resp_1", "object": "response", "status": "completed", "model": "gpt-5",
        "output": [{"type": "message", "id": "m1", "role": "assistant",
                    "content": [{"type": "output_text", "text": "ok"}]}],
        "usage": {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2}
    });
    let event = json!({"type": "response.completed", "response": reply});
    format!("data: {event}\n\n")
}

/// Send `req` on the `auth_kind` lane and read the body the upstream received.
async fn send(auth_kind: AuthKind, stream: bool, req: &ChatRequest) -> Sent {
    let server = MockServer::start().await;
    let reply = ResponseTemplate::new(200)
        .insert_header("content-type", "text/event-stream")
        .set_body_string(completed_sse());
    Mock::given(method("POST"))
        .respond_with(reply)
        .mount(&server)
        .await;
    let mut cfg = OpenAiResponsesConfig::new("own-choice", "k");
    cfg.auth = Arc::new(StaticToken::new("test-token"));
    cfg.account_id = Some("acct".into());
    cfg.base_url = server.uri();
    cfg.auth_kind = auth_kind;
    let provider = provider_with_scratch_jar(cfg);
    let tap = WireTap::default();
    let mut tapped = req.clone();
    tapped.routectl_internal.wire_tap = Some(tap.clone());

    let before = shape_drops();
    if stream {
        let mut chunks = provider.stream(tapped).await.expect("stream opens");
        while chunks.next().await.is_some() {}
    } else {
        provider.complete(tapped).await.expect("completes");
    }
    let shape_drops = shape_drops() - before;

    let received = server.received_requests().await.expect("recording");
    let choice_edits = tap
        .take_request()
        .edits(Leg::Request)
        .iter()
        .filter(|e| e.path().starts_with("/tool_choice"))
        .map(|e| (e.site(), e.path().to_string(), e.kind()))
        .collect();
    let events = routectl_testkit::capture_events(|| {
        provider.normalize_request(req).expect("body assembles");
    });
    Sent {
        body: serde_json::from_slice(&received[0].body).expect("JSON body"),
        choice_edits,
        shape_drops,
        logs: format!("{events:?}"),
    }
}

/// The tools a request declares beside its function, and the choice of one.
type Row = (&'static str, Vec<Value>, Value);

/// Choices that select a tool other than a function the client runs.
fn choices_of_other_tools() -> Vec<Row> {
    let mcp = || {
        vec![json!({"type": "mcp", "server_label": LABEL,
                         "server_url": "https://mcp.example.com"})]
    };
    let mut rows = vec![
        (
            "mcp with a name",
            mcp(),
            json!({"type": "mcp", "server_label": LABEL, "name": "find"}),
        ),
        (
            "mcp named like the function",
            mcp(),
            json!({"type": "mcp", "server_label": LABEL, "name": "look"}),
        ),
        (
            "mcp without a name",
            mcp(),
            json!({"type": "mcp", "server_label": LABEL}),
        ),
        (
            "unknown type with a name",
            vec![json!({"type": "future_tool", "name": "x"})],
            json!({"type": "future_tool", "name": "x", "mode": {"deep": [1]}}),
        ),
        (
            "undeclared tool",
            vec![],
            json!({"type": "future_tool", "name": "x"}),
        ),
    ];
    for kind in [
        "web_search",
        "web_search_2025_08_26",
        "web_search_preview",
        "web_search_preview_2025_03_11",
        "file_search",
        "future_tool",
    ] {
        rows.push((kind, vec![json!({"type": kind})], json!({"type": kind})));
    }
    rows
}

fn allowed_tools_lists() -> Vec<Row> {
    let entries = json!([
        {"type": "function", "name": "look"},
        {"type": "mcp", "server_label": LABEL},
        {"type": "web_search"}
    ]);
    let list = |name, choice| (name, vec![json!({"type": "web_search"})], choice);
    vec![
        list(
            "required list",
            json!({"type": "allowed_tools", "mode": "required", "tools": entries}),
        ),
        list(
            "auto list",
            json!({"type": "allowed_tools", "mode": "auto", "tools": entries}),
        ),
        list(
            "list without a mode",
            json!({"type": "allowed_tools", "tools": entries}),
        ),
        list(
            "list with an unknown mode",
            json!({"type": "allowed_tools", "mode": "later", "tools": entries}),
        ),
        list(
            "list without tools",
            json!({"type": "allowed_tools", "mode": "required"}),
        ),
        list(
            "empty list",
            json!({"type": "allowed_tools", "mode": "required", "tools": []}),
        ),
        list(
            "list in the Chat form",
            json!({"type": "allowed_tools",
                   "allowed_tools": {"mode": "required", "tools": entries}}),
        ),
    ]
}

#[tokio::test]
async fn a_responses_clients_own_choice_is_sent_as_written_on_a_lane_of_its_format() {
    for (name, tools, choice) in choices_of_other_tools()
        .into_iter()
        .chain(allowed_tools_lists())
    {
        for auth_kind in FULL_FORMAT_LANES {
            for stream in [false, true] {
                let row = format!("{name}, {auth_kind:?}, stream={stream}");
                let req = request(RequestProvenance::ResponsesIngress, &tools, choice.clone());

                let sent = send(auth_kind, stream, &req).await;

                assert_eq!(sent.body["tool_choice"], choice, "{row}");
                let sent_tools = sent.body["tools"].as_array().expect("tools");
                assert_eq!(sent_tools[1..], tools[..], "{row}");
                assert_eq!(sent.choice_edits, [], "{row}");
                assert_eq!(sent.shape_drops, 0, "{row}");
                assert!(!sent.logs.contains(LABEL), "{row}: {}", sent.logs);
            }
        }
    }
}

#[tokio::test]
async fn mantle_leaves_out_and_counts_a_choice_of_a_tool_it_is_not_sent() {
    for (name, tools, choice) in choices_of_other_tools() {
        for stream in [false, true] {
            let row = format!("{name}, stream={stream}");
            let req = request(RequestProvenance::ResponsesIngress, &tools, choice.clone());

            let sent = send(AuthKind::BedrockMantle, stream, &req).await;

            assert_eq!(sent.body.get("tool_choice"), None, "{row}");
            let sent_tools = sent.body["tools"].as_array().expect("tools");
            assert_eq!(sent_tools.len(), 1, "{row}: the function alone");
            assert_eq!(
                sent.choice_edits,
                [(
                    EditSite::AuthSurfaceGate,
                    "/tool_choice".to_string(),
                    EditKind::Remove
                )],
                "{row}"
            );
            assert_eq!(sent.shape_drops, 1, "{row}");
            assert!(sent.logs.contains("tool_choice"), "{row}: {}", sent.logs);
            assert!(!sent.logs.contains(LABEL), "{row}: {}", sent.logs);
        }
    }
}

#[tokio::test]
async fn modes_and_functions_of_a_responses_client_keep_their_translation() {
    let named = json!({"type": "function", "name": "look"});
    for auth_kind in [
        AuthKind::ApiKey,
        AuthKind::ChatgptOauth,
        AuthKind::BedrockMantle,
    ] {
        for (choice, want) in [
            (json!({"type": "auto"}), json!("auto")),
            (json!({"type": "any"}), json!("required")),
            (json!({"type": "required"}), json!("required")),
            (json!({"type": "none"}), json!("none")),
            (json!({"type": "tool", "name": "look"}), named.clone()),
            (
                json!({"type": "function", "function": {"name": "look"}}),
                named.clone(),
            ),
        ] {
            let req = request(RequestProvenance::ResponsesIngress, &[], choice.clone());

            let sent = send(auth_kind, false, &req).await;

            assert_eq!(sent.body["tool_choice"], want, "{auth_kind:?} {choice}");
            assert_eq!(sent.choice_edits, [], "{auth_kind:?} {choice}");
        }
    }
}

#[tokio::test]
async fn a_custom_choice_without_a_name_is_left_out_and_declared() {
    for auth_kind in FULL_FORMAT_LANES {
        let req = request(
            RequestProvenance::ResponsesIngress,
            &[],
            json!({"type": "custom"}),
        );

        let sent = send(auth_kind, false, &req).await;

        assert_eq!(sent.body.get("tool_choice"), None, "{auth_kind:?}");
        assert_eq!(sent.shape_drops, 1, "{auth_kind:?}");
        assert_eq!(
            sent.choice_edits,
            [(
                EditSite::DialectFieldStrip,
                "/tool_choice".to_string(),
                EditKind::Remove
            )],
            "{auth_kind:?}"
        );
    }
}

/// The same values from a client of another format are not in the lane's own.
#[tokio::test]
async fn another_formats_client_keeps_the_translation_of_its_choice() {
    let named = json!({"type": "mcp", "server_label": LABEL, "name": "look"});
    let nameless = json!({"type": "future_tool"});
    for provenance in [
        RequestProvenance::OpenaiIngress,
        RequestProvenance::AnthropicIngress,
    ] {
        for auth_kind in [
            AuthKind::ApiKey,
            AuthKind::ChatgptOauth,
            AuthKind::BedrockMantle,
        ] {
            let row = format!("{provenance:?} {auth_kind:?}");

            let of_named = send(auth_kind, false, &request(provenance, &[], named.clone())).await;
            let of_nameless = send(
                auth_kind,
                false,
                &request(provenance, &[], nameless.clone()),
            )
            .await;

            let function = json!({"type": "function", "name": "look"});
            assert_eq!(of_named.body["tool_choice"], function, "{row}");
            assert_eq!(of_nameless.body.get("tool_choice"), None, "{row}");
            assert_eq!(of_nameless.shape_drops, 1, "{row}");
        }
    }
}

/// `req` as it reaches the egress after routectl took the tools `is_removed`
/// accepts off it: the client's own body still declares them.
fn without_tools(
    mut req: ChatRequest,
    client_tools: &[Value],
    is_removed: impl Fn(&Value) -> bool,
) -> ChatRequest {
    let client = json!({"tools": client_tools, "tool_choice": req.tool_choice});
    req.routectl_internal.ingress_wire = Some(IngressWire {
        dialect: IngressDialect::Responses,
        client_version: None,
        bytes: serde_json::to_vec(&client).expect("client body").into(),
    });
    let tools = req.tools.as_mut().expect("tools");
    tools.retain(|td| !matches!(td, ToolDef::Other(v) if is_removed(v)));
    req
}

fn without_tools_typed(req: ChatRequest, client_tools: &[Value], removed: &str) -> ChatRequest {
    without_tools(req, client_tools, |tool| tool["type"] == removed)
}

#[tokio::test]
async fn a_choice_is_left_out_with_a_tool_taken_off_before_the_body_is_built() {
    let tool = json!({"type": "future_tool"});
    let other = json!({"type": "other_tool"});
    let left_out = |choice: &Value, removed: &str| {
        let tools = [tool.clone(), other.clone()];
        let req = request(RequestProvenance::ResponsesIngress, &tools, choice.clone());
        without_tools_typed(req, &tools, removed)
    };
    for auth_kind in FULL_FORMAT_LANES {
        for stream in [false, true] {
            for (name, choice, removed, is_sent) in [
                ("its tool was removed", &tool, "future_tool", false),
                ("another tool was removed", &tool, "other_tool", true),
                (
                    "its tool was never declared",
                    &json!({"type": "undeclared_tool"}),
                    "other_tool",
                    true,
                ),
            ] {
                let row = format!("{name}, {auth_kind:?}, stream={stream}");

                let sent = send(auth_kind, stream, &left_out(choice, removed)).await;

                let want = is_sent.then_some(choice);
                assert_eq!(sent.body.get("tool_choice"), want, "{row}");
                assert_eq!(sent.shape_drops, u64::from(!is_sent), "{row}");
                assert_eq!(sent.choice_edits.len(), usize::from(!is_sent), "{row}");
            }
        }
    }
}

/// Another tool of the same type does not stand in for the one the choice
/// selects, alone or as an entry of a list.
#[tokio::test]
async fn a_choice_goes_with_its_own_tool_and_not_with_another_of_its_type() {
    let server = |label: &str| json!({"type": "mcp", "server_label": label});
    let future = |name: &str| json!({"type": "future_tool", "name": name});
    let look = json!({"type": "function", "name": "look"});
    let servers = [server("chosen"), server("other")];
    let futures = [future("chosen"), future("other")];
    let namesake = [future("look"), future("other")];
    let nameless = [json!({"type": "future_tool"}), future("other")];
    let find = json!({"type": "mcp", "server_label": "chosen", "name": "find"});
    let any_server = json!({"type": "mcp"});
    // The tools declared, which of them is taken off, the choice, and whether
    // it is still sent.
    let rows = [
        ("its server", &servers, 0, server("chosen"), false),
        ("a tool of its server", &servers, 0, find.clone(), false),
        ("another server", &servers, 1, server("chosen"), true),
        ("another server's tool", &servers, 1, find, true),
        ("one of any servers", &servers, 0, any_server, true),
        ("its named tool", &futures, 0, future("chosen"), false),
        ("another named tool", &futures, 1, future("chosen"), true),
        (
            "its nameless tool",
            &nameless,
            0,
            json!({"type": "future_tool", "name": "x"}),
            false,
        ),
        ("a function's namesake", &namesake, 0, future("look"), false),
    ];
    for (name, tools, removed, choice, is_sent) in rows {
        let list =
            |entries: Value| json!({"type": "allowed_tools", "mode": "auto", "tools": entries});
        let kept = if is_sent {
            json!([look, choice])
        } else {
            json!([look])
        };
        let sends = [
            (choice.clone(), is_sent.then(|| choice.clone())),
            (list(json!([look, choice])), Some(list(kept))),
        ];
        for (choice, want) in sends {
            for auth_kind in FULL_FORMAT_LANES {
                for stream in [false, true] {
                    let row = format!("{name}: {choice}, {auth_kind:?}, stream={stream}");
                    let req = request(RequestProvenance::ResponsesIngress, tools, choice.clone());
                    let req = without_tools(req, tools, |tool| *tool == tools[removed]);

                    let sent = send(auth_kind, stream, &req).await;

                    assert_eq!(sent.body.get("tool_choice"), want.as_ref(), "{row}");
                }
            }
        }
    }
}

/// The client's body can be long, so it is read again only to tell a tool that
/// was taken off from one never declared, and once for a whole list.
#[test]
fn the_clients_body_is_parsed_only_for_a_missing_tool_and_once() {
    let tools = [
        json!({"type": "future_tool"}),
        json!({"type": "other_tool"}),
    ];
    let gone = json!({"type": "future_tool"});
    let here = json!({"type": "other_tool"});
    let undeclared = json!({"type": "undeclared_tool"});
    let list = |entries: Value| json!({"type": "allowed_tools", "mode": "auto", "tools": entries});
    let rows = [
        ("tool there", here.clone(), 0),
        ("tool gone", gone.clone(), 1),
        ("list, all there", list(json!([here, here])), 0),
        (
            "list, three missing",
            list(json!([gone, here, undeclared, gone])),
            1,
        ),
        ("a mode", json!("auto"), 0),
    ];
    for (name, choice, want) in rows {
        let req = request(RequestProvenance::ResponsesIngress, &tools, choice);
        let req = without_tools_typed(req, &tools, "future_tool");
        let provider = provider_with_scratch_jar(OpenAiResponsesConfig::new("own-choice", "k"));
        let before = client_body_parses();

        provider.normalize_request(&req).expect("body assembles");

        assert_eq!(client_body_parses() - before, want, "{name}");
    }
}

/// A list only OpenAI's format has reaches both of its lanes in that format,
/// whatever shape a Chat client wrote it in.
#[tokio::test]
async fn a_chat_clients_list_is_sent_in_openais_flat_form() {
    let tools = [
        json!({"type": "mcp", "server_label": LABEL, "server_url": "https://mcp.example.com"}),
        json!({"type": "web_search"}),
    ];
    let nested = json!([
        {"type": "function", "function": {"name": "look"}},
        {"type": "mcp", "server_label": LABEL, "name": "find"}
    ]);
    let flat = json!([
        {"type": "function", "name": "look"},
        {"type": "mcp", "server_label": LABEL, "name": "find"}
    ]);
    for auth_kind in FULL_FORMAT_LANES {
        for mode in ["required", "auto"] {
            for stream in [false, true] {
                let row = format!("{auth_kind:?} {mode} stream={stream}");
                let written = json!({"type": "allowed_tools",
                                     "allowed_tools": {"mode": mode, "tools": nested}});
                let of = |choice| request(RequestProvenance::OpenaiIngress, &tools, choice);
                let mut want = send(auth_kind, stream, &of(json!("required"))).await.body;
                want["tool_choice"] = json!({"type": "allowed_tools", "mode": mode, "tools": flat});

                let sent = send(auth_kind, stream, &of(written)).await;

                assert_eq!(sent.body, want, "{row}");
                assert_eq!(sent.shape_drops, 0, "{row}");
                assert!(!sent.logs.contains(LABEL), "{row}: {}", sent.logs);
            }
        }
    }
}

#[tokio::test]
async fn a_choice_is_sent_while_a_container_still_declares_its_tool() {
    let tool = json!({"type": "future_tool"});
    let container = json!({"type": "namespace", "name": "ns", "tools": [tool]});
    let tools = [tool.clone(), container.clone()];
    let req = request(
        RequestProvenance::ResponsesIngress,
        &tools[..1],
        tool.clone(),
    );
    let mut req = without_tools_typed(req, &tools, "future_tool");
    req.routectl_internal.responses_namespaces.containers =
        vec![routectl_core::schema::ResponsesNamespaceContainer {
            index: 1,
            raw: container,
        }];

    let sent = send(AuthKind::ApiKey, false, &req).await;

    assert_eq!(sent.body["tool_choice"], tool);
}

/// Every entry but that of the tool routectl took off stays as written, one the
/// client never declared included.
#[tokio::test]
async fn a_list_loses_only_the_entry_of_a_tool_taken_off_before_the_body_is_built() {
    let gone = json!({"type": "future_tool"});
    let tools = [gone.clone(), json!({"type": "other_tool"})];
    let function = json!({"type": "function", "name": "look", "parameters": {"type": "object"}});
    let client_tools = [function, tools[0].clone(), tools[1].clone()];
    let kept = json!([
        {"type": "function", "name": "look", "note": 1},
        {"type": "other_tool"},
        {"type": "undeclared_tool"},
        "look"
    ]);
    let mut all = kept.clone();
    all.as_array_mut().expect("entries").insert(1, gone.clone());
    let flat =
        |mode: &str, tools: &Value| json!({"type": "allowed_tools", "mode": mode, "tools": tools});
    let nested = |tools: &Value| json!({"type": "allowed_tools", "allowed_tools": {"mode": "required", "tools": tools}});
    let bare = |tools: &Value| json!({"type": "allowed_tools", "tools": tools});
    let alone = json!([gone]);
    // The choice, what is sent for it, and how often it is counted.
    let rows = [
        (flat("required", &all), flat("required", &kept), 0),
        (flat("auto", &all), flat("auto", &kept), 0),
        (nested(&all), nested(&kept), 0),
        (bare(&all), bare(&kept), 0),
        (flat("required", &alone), json!("none"), 1),
        (flat("auto", &alone), json!("none"), 1),
    ];
    for (choice, want, count) in rows {
        for auth_kind in FULL_FORMAT_LANES {
            for stream in [false, true] {
                let row = format!("{choice}, {auth_kind:?}, stream={stream}");
                let req = request(RequestProvenance::ResponsesIngress, &tools, choice.clone());
                let whole = send(auth_kind, stream, &req).await;
                let req = without_tools_typed(req, &client_tools, "future_tool");

                let sent = send(auth_kind, stream, &req).await;

                assert_eq!(whole.body["tool_choice"], choice, "{row}: nothing removed");
                assert_eq!(sent.body["tool_choice"], want, "{row}");
                assert_eq!(sent.shape_drops, count, "{row}");
                let edit = (
                    EditSite::DialectFieldStrip,
                    "/tool_choice".to_string(),
                    EditKind::Rewrite,
                );
                assert_eq!(sent.choice_edits, [edit], "{row}");
            }
        }
    }
}

/// Mantle has no list, so the choice sent in its place is one edit and at most
/// one loss.
#[tokio::test]
async fn a_responses_clients_list_is_one_edit_and_one_loss_on_mantle() {
    let look = json!({"type": "function", "name": "look"});
    let hosted = json!({"type": "web_search"});
    let list =
        |mode: &str, tools: Value| json!({"type": "allowed_tools", "mode": mode, "tools": tools});
    let rows = [
        (
            list("required", json!([look])),
            look.clone(),
            EditKind::Rewrite,
            0,
        ),
        (
            list("required", json!([hosted])),
            json!("none"),
            EditKind::Rewrite,
            1,
        ),
        (
            list("auto", json!([look])),
            Value::Null,
            EditKind::Remove,
            1,
        ),
    ];
    for (choice, want, kind, count) in rows {
        let tools = std::slice::from_ref(&hosted);
        let req = request(RequestProvenance::ResponsesIngress, tools, choice.clone());

        let sent = send(AuthKind::BedrockMantle, false, &req).await;

        assert_eq!(sent.body["tool_choice"], want, "{choice}");
        assert_eq!(sent.shape_drops, count, "{choice}");
        let edit = (EditSite::AuthSurfaceGate, "/tool_choice".to_string(), kind);
        assert_eq!(sent.choice_edits, [edit], "{choice}");
    }
}
