//! The body each egress builds for a choice that limits a turn to some of its
//! tools, read off the real provider, with what is counted and reported of it.

use futures::StreamExt;
use routectl_core::wire_check::{EditKind, EditSite, EgressKind, Leg, WireTap};
use routectl_core::{
    ChatRequest, CustomTool, Message, MessageContent, ReasoningConfig, RequestObservation,
    RequestProvenance as From, Role, ToolDef, TranslationReport,
};
use serde_json::{Value, json};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::carried_tool_egress_tests::{mantle_provider_at, providers_of};
use crate::effort::egress_effort;
use crate::egress_withholds_choice;
use crate::translation_drop_metrics::translation_drop_snapshot;

const CLAUDE: &str = "anthropic.claude-sonnet-4-5";
const CLASS: &str = "tool_choice_shape_unrepresentable";

/// The egress kinds whose format has no list of allowed tools.
const WITHOUT_A_LIST: [EgressKind; 7] = [
    EgressKind::AnthropicApi,
    EgressKind::AnthropicApiMantle,
    EgressKind::BedrockInvoke,
    EgressKind::BedrockConverse,
    EgressKind::OpenaiCompat,
    EgressKind::OpenaiCompatMantle,
    EgressKind::OpenaiResponsesMantle,
];

fn tool(name: &str) -> ToolDef {
    let declared = json!({"type": "function", "name": name, "parameters": {"type": "object"}});
    ToolDef::Custom(CustomTool::from_responses_function(&declared).expect("a function"))
}

fn search() -> ToolDef {
    ToolDef::Other(json!({"type": "web_search"}))
}

fn freeform(name: &str) -> ToolDef {
    ToolDef::Other(json!({"type": "custom", "custom": {"name": name}}))
}

fn three() -> Vec<ToolDef> {
    vec![tool("a"), tool("b"), tool("c")]
}

fn entry(name: &str) -> Value {
    json!({"type": "function", "name": name})
}

fn named(name: &str) -> Value {
    json!({"type": "function", "function": {"name": name}})
}

/// The list in both client shapes: OpenAI's Responses and Chat formats.
fn shapes(mode: &str, entries: &Value) -> [Value; 2] {
    [
        json!({"type": "allowed_tools", "mode": mode, "tools": entries}),
        json!({"type": "allowed_tools", "allowed_tools": {"mode": mode, "tools": entries}}),
    ]
}

fn request(from: From, tools: Vec<ToolDef>, choice: Value) -> ChatRequest {
    let mut req = ChatRequest {
        model: CLAUDE.into(),
        messages: vec![Message {
            refusal: None,
            role: Role::User,
            content: MessageContent::Text("hi".into()),
            reasoning: None,
            reasoning_details: vec![],
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extras: serde_json::Map::new(),
        }]
        .into(),
        max_tokens: Some(4096),
        reasoning: Some(ReasoningConfig {
            enabled: Some(true),
            effort: Some("high".into()),
            ..Default::default()
        }),
        tools: Some(tools),
        tool_choice: Some(choice),
        ..Default::default()
    };
    req.routectl_internal.provenance = from;
    req
}

/// What one request comes to on one egress.
#[derive(Debug, Clone, PartialEq)]
struct Sent {
    body: Value,
    withheld: Vec<String>,
    withholds_choice: bool,
    effort: Option<String>,
}

fn drops() -> u64 {
    let counted = translation_drop_snapshot().into_iter();
    counted
        .filter(|entry| entry.drop_class == CLASS)
        .map(|entry| entry.drop_count)
        .sum()
}

/// What `egress` makes of `req`, and how often it counted the choice.
fn send(egress: EgressKind, req: &ChatRequest) -> (Sent, u64) {
    let report = TranslationReport::default();
    let mut req = req.clone();
    req.routectl_internal.translation_report = Some(report.clone());
    let provider = &providers_of(egress, CLAUDE)[0];
    let before = drops();
    let body = provider.normalize_request(&req).expect("body assembles");
    let counted = drops() - before;
    let mut withheld: Vec<String> = report
        .take_withheld_capabilities()
        .iter()
        .map(|key| key.as_str().to_string())
        .collect();
    withheld.sort();
    let sent = Sent {
        body,
        withheld,
        withholds_choice: egress_withholds_choice(egress, CLAUDE, &req),
        effort: egress_effort(egress, CLAUDE, &req).map(std::borrow::Cow::into_owned),
    };
    (sent, counted)
}

/// Whether the router is told that the body forces no call.
fn is_reported(sent: &Sent) -> bool {
    sent.withheld.iter().any(|key| key == "forced_tool_choice")
}

/// The choice of `body`, in whichever slot its wire keeps one.
fn choice_of(body: &Value) -> Value {
    [
        "/tool_choice",
        "/toolConfig/toolChoice",
        "/toolConfig/functionCallingConfig",
    ]
    .iter()
    .find_map(|slot| body.pointer(slot))
    .cloned()
    .unwrap_or_default()
}

fn holds_tools(body: &Value) -> bool {
    ["/tools", "/toolConfig/tools"]
        .iter()
        .filter_map(|slot| body.pointer(slot).and_then(Value::as_array))
        .any(|tools| !tools.is_empty())
}

/// How the format of `egress` says that no tool may be called.
fn forbidding(egress: EgressKind) -> Value {
    match egress {
        EgressKind::AnthropicApi | EgressKind::AnthropicApiMantle | EgressKind::BedrockInvoke => {
            json!({"type": "none"})
        }
        EgressKind::BedrockConverse => Value::Null,
        EgressKind::Gemini => json!({"mode": "NONE"}),
        _ => json!("none"),
    }
}

#[test]
fn a_required_list_of_several_tools_is_sent_as_the_formats_required() {
    for egress in WITHOUT_A_LIST {
        let (plain, _) = send(egress, &request(From::Library, three(), json!("required")));
        assert!(!choice_of(&plain.body).is_null(), "{egress:?}: premise");

        for list in shapes("required", &json!([entry("a"), named("b"), entry("a")])) {
            let sent = send(egress, &request(From::Library, three(), list.clone()));

            assert_eq!(sent.0, plain, "{egress:?} {list}");
            assert_eq!(sent.1, 1, "{egress:?} {list}");
        }
    }
}

#[test]
fn a_required_list_with_one_callable_tool_forces_that_tool() {
    let entries = [
        json!([entry("b")]),
        json!([entry("b"), "b"]),
        json!([entry("b"), entry("gone")]),
        json!([entry("b"), {"type": "mcp", "server_label": "s", "name": "a"}]),
    ];
    for egress in WITHOUT_A_LIST {
        let (plain, _) = send(egress, &request(From::Library, three(), named("b")));
        assert!(!choice_of(&plain.body).is_null(), "{egress:?}: premise");

        for list in entries.iter().flat_map(|e| shapes("required", e)) {
            let sent = send(egress, &request(From::Library, three(), list.clone()));

            assert_eq!(sent, (plain.clone(), 0), "{egress:?} {list}");
        }
    }
}

/// Choices that end in no call being demanded: what is sent, and whether the
/// tools go out too.
#[test]
fn a_list_that_demands_nothing_or_allows_nothing_that_is_sent_is_counted_once() {
    let gone = json!([entry("gone")]);
    for egress in WITHOUT_A_LIST {
        let nothing = Value::Null;
        let mut rows = vec![
            (
                "auto, two",
                three(),
                shapes("auto", &json!([entry("a"), entry("b")])),
                nothing.clone(),
                true,
            ),
            (
                "auto, one",
                three(),
                shapes("auto", &json!([entry("a")])),
                nothing.clone(),
                true,
            ),
            (
                "auto, none left",
                three(),
                shapes("auto", &gone),
                forbidding(egress),
                true,
            ),
            (
                "required, none left",
                three(),
                shapes("required", &gone),
                forbidding(egress),
                true,
            ),
            (
                "required, no tool",
                vec![],
                shapes("required", &gone),
                nothing.clone(),
                false,
            ),
            (
                "auto, no tool",
                vec![],
                shapes("auto", &gone),
                nothing.clone(),
                false,
            ),
            (
                "unknown mode",
                three(),
                shapes("some", &json!([entry("a")])),
                nothing.clone(),
                true,
            ),
            (
                "empty list",
                three(),
                shapes("required", &json!([])),
                nothing.clone(),
                true,
            ),
        ];
        let bare = [
            json!({"type": "allowed_tools", "tools": [entry("a")]}),
            json!({"type": "allowed_tools", "mode": "required"}),
        ];
        rows.push(("a member missing", three(), bare, nothing, true));
        for (name, tools, lists, want, has_tools) in rows {
            for list in lists {
                let (sent, counted) = send(egress, &request(From::Library, tools.clone(), list));

                assert_eq!(choice_of(&sent.body), want, "{egress:?} {name}");
                assert_eq!(holds_tools(&sent.body), has_tools, "{egress:?} {name}");
                assert_eq!(counted, 1, "{egress:?} {name}");
                assert!(is_reported(&sent), "{egress:?} {name}: {:?}", sent.withheld);
                let is_required = name.starts_with("required");
                assert_eq!(sent.withholds_choice, is_required, "{egress:?} {name}");
            }
        }
    }
}

/// Every egress is sent a list naming a tool it leaves out, beside one it sends.
#[test]
fn a_tool_the_body_leaves_out_does_not_count_as_callable() {
    let tools = || vec![tool("a"), tool("b"), freeform("free"), search()];
    let left_out = json!({"type": "custom", "custom": {"name": "free"}});
    for egress in WITHOUT_A_LIST {
        let (plain, _) = send(
            egress,
            &request(From::ResponsesIngress, tools(), named("a")),
        );
        for list in shapes("required", &json!([left_out, entry("a")])) {
            let (sent, counted) = send(egress, &request(From::ResponsesIngress, tools(), list));

            assert_eq!(sent.body, plain.body, "{egress:?}");
            assert_eq!(counted, 0, "{egress:?}");
        }
    }
}

/// The Chat body carries a Chat client's freeform tool and no choice naming one.
#[test]
fn a_list_of_one_chat_freeform_tool_stays_required() {
    let tools = || vec![tool("a"), freeform("free")];
    let entries = json!([{"type": "custom", "custom": {"name": "free"}}]);
    for list in shapes("required", &entries) {
        let (sent, counted) = send(
            EgressKind::OpenaiCompat,
            &request(From::OpenaiIngress, tools(), list),
        );

        assert_eq!(sent.body["tool_choice"], "required");
        assert_eq!(sent.body["tools"].as_array().map(Vec::len), Some(2));
        assert_eq!(counted, 1);
    }
}

#[test]
fn on_claudes_api_the_hosted_search_is_one_callable_tool() {
    let forced = json!({"type": "tool", "name": "web_search"});
    let by_type = json!({"type": "web_search"});
    let twice = || vec![tool("look"), search(), search()];
    let rows = [
        ("by type", json!([by_type]), forced.clone(), 0),
        ("as a function", json!([entry("web_search")]), forced, 0),
        (
            "and a function",
            json!([by_type, entry("look")]),
            json!({"type": "any"}),
            1,
        ),
        (
            "a function alone",
            json!([entry("look")]),
            json!({"type": "tool", "name": "look"}),
            0,
        ),
    ];
    for (name, entries, want, count) in rows {
        for list in shapes("required", &entries) {
            let req = request(From::ResponsesIngress, twice(), list);
            let (sent, counted) = send(EgressKind::AnthropicApi, &req);

            assert_eq!(choice_of(&sent.body), want, "{name}");
            assert_eq!(counted, count, "{name}");
            assert_eq!(sent.body["thinking"], Value::Null, "{name}");
            assert_eq!(sent.effort, None, "{name}");
        }
    }
}

/// OpenAI's own flat form, whatever shape the client wrote.
#[test]
fn a_client_of_another_format_gets_openais_flat_list_on_openai_responses() {
    let dated = || ToolDef::Other(json!({"type": "web_search_20250305", "name": "web_search"}));
    let mcp = || ToolDef::Other(json!({"type": "mcp", "server_label": "s", "server_url": "u"}));
    let tools = || vec![tool("a"), tool("b"), dated(), mcp()];
    let entries = json!([
        named("a"),
        {"type": "web_search_20250305"},
        {"type": "mcp", "server_label": "s"},
        entry("gone"),
    ]);
    for mode in ["required", "auto"] {
        for list in shapes(mode, &entries) {
            let req = request(From::AnthropicIngress, tools(), list);
            let (sent, counted) = send(EgressKind::OpenaiResponses, &req);

            let want = json!({"type": "allowed_tools", "mode": mode, "tools": [
                entry("a"), {"type": "web_search"}, {"type": "mcp", "server_label": "s"}]});
            assert_eq!(sent.body["tool_choice"], want);
            assert_eq!(counted, 0, "{mode}");
            assert!(!sent.withholds_choice, "{mode}");
            assert_eq!(is_reported(&sent), mode == "auto", "{mode}");
        }
    }
    let rows = [
        (
            "none left",
            three(),
            shapes("required", &json!([entry("gone")])),
            json!("none"),
            true,
        ),
        (
            "no tool",
            vec![],
            shapes("required", &json!([entry("gone")])),
            Value::Null,
            true,
        ),
        (
            "no mode",
            three(),
            shapes("some", &json!([entry("a")])),
            Value::Null,
            false,
        ),
    ];
    for (name, tools, lists, want, withholds) in rows {
        for list in lists {
            let req = request(From::OpenaiIngress, tools.clone(), list);
            let (sent, counted) = send(EgressKind::OpenaiResponses, &req);

            assert_eq!(choice_of(&sent.body), want, "{name}");
            assert_eq!(counted, 1, "{name}");
            assert_eq!(sent.withholds_choice, withholds, "{name}");
        }
    }
}

/// An `mcp` entry with a name allows one tool of its server, so without the
/// name the list would allow them all.
#[test]
fn an_mcp_entry_goes_to_openai_with_the_tool_name_its_client_gave() {
    let server = |label: &str| {
        ToolDef::Other(
            json!({"type": "mcp", "server_label": label, "server_url": "u",
                              "authorization": "secret", "allowed_tools": ["read", "list"]}),
        )
    };
    let tools = || {
        let titled = json!({"type": "mcp", "name": "srv", "server_label": "u"});
        vec![tool("a"), server("s"), server("t"), ToolDef::Other(titled)]
    };
    let whole = |label: &str| json!({"type": "mcp", "server_label": label});
    let named =
        |label: &str, name: &str| json!({"type": "mcp", "server_label": label, "name": name});
    let mut noted = named("s", "read");
    noted["note"] = json!("private");
    noted["server_url"] = json!("private");
    let rows = [
        (
            "one",
            json!([named("s", "read")]),
            json!([named("s", "read")]),
        ),
        (
            "two of one server",
            json!([named("s", "read"), named("s", "list")]),
            json!([named("s", "read"), named("s", "list")]),
        ),
        (
            "one written twice",
            json!([named("s", "read"), named("s", "read")]),
            json!([named("s", "read")]),
        ),
        (
            "of two servers, beside a function",
            json!([named("t", "read"), entry("a"), whole("s")]),
            json!([entry("a"), whole("s"), named("t", "read")]),
        ),
        (
            "beside its whole server",
            json!([named("s", "read"), whole("s")]),
            json!([named("s", "read"), whole("s")]),
        ),
        (
            "a name that is null",
            json!([{"type": "mcp", "server_label": "s", "name": null}]),
            json!([whole("s")]),
        ),
        ("other members", json!([noted]), json!([named("s", "read")])),
        (
            "a server not declared",
            json!([named("gone", "read"), named("s", "read")]),
            json!([named("s", "read")]),
        ),
        (
            "a function named like a server's declaration",
            json!([entry("srv")]),
            json!([{"type": "mcp", "name": "srv", "server_label": "u"}]),
        ),
        (
            "no server",
            json!([{"type": "mcp", "name": "read"}]),
            json!([{"type": "mcp", "name": "read"}]),
        ),
    ];
    for (name, entries, want) in rows {
        for from in [From::OpenaiIngress, From::AnthropicIngress] {
            for mode in ["required", "auto"] {
                for list in shapes(mode, &entries) {
                    let req = request(from, tools(), list);
                    let (sent, counted) = send(EgressKind::OpenaiResponses, &req);

                    let want = json!({"type": "allowed_tools", "mode": mode, "tools": want});
                    assert_eq!(sent.body["tool_choice"], want, "{name} {from:?}");
                    assert_eq!(counted, 0, "{name} {from:?}");
                }
            }
        }
    }
}

#[test]
fn gemini_gets_the_names_a_required_list_allows() {
    let gone = json!([entry("gone")]);
    let two = json!([entry("a"), named("b"), entry("gone")]);
    let any = |names: Value| json!({"mode": "ANY", "allowedFunctionNames": names});
    // What is sent, how often it is counted, and whether a call it demanded is lost.
    let rows = [
        (
            "required, two",
            three(),
            shapes("required", &two),
            any(json!(["a", "b"])),
            0,
            false,
        ),
        (
            "required, one",
            three(),
            shapes("required", &json!([entry("c")])),
            any(json!(["c"])),
            0,
            false,
        ),
        (
            "auto",
            three(),
            shapes("auto", &two),
            json!({"mode": "AUTO"}),
            1,
            false,
        ),
        (
            "auto, none left",
            three(),
            shapes("auto", &gone),
            json!({"mode": "NONE"}),
            1,
            false,
        ),
        (
            "required, none left",
            three(),
            shapes("required", &gone),
            json!({"mode": "NONE"}),
            1,
            true,
        ),
        (
            "no tool",
            vec![],
            shapes("required", &gone),
            Value::Null,
            1,
            true,
        ),
        (
            "no known mode",
            three(),
            shapes("some", &two),
            Value::Null,
            1,
            false,
        ),
    ];
    for (name, tools, lists, want, count, withholds) in rows {
        for list in lists {
            let req = request(From::OpenaiIngress, tools.clone(), list);
            let (sent, counted) = send(EgressKind::Gemini, &req);

            assert_eq!(choice_of(&sent.body), want, "{name}");
            assert_eq!(counted, count, "{name}");
            assert_eq!(sent.withholds_choice, withholds, "{name}");
        }
    }
}

#[test]
fn gemini_reads_a_messages_clients_none_as_none() {
    let req = request(From::AnthropicIngress, three(), json!({"type": "none"}));

    let (sent, counted) = send(EgressKind::Gemini, &req);

    assert_eq!(choice_of(&sent.body), json!({"mode": "NONE"}));
    assert!(holds_tools(&sent.body));
    assert_eq!(counted, 0);
}

/// `none` allows no call, so there is none to limit.
#[test]
fn one_call_at_a_time_is_not_written_beside_none() {
    let emptied = shapes("required", &json!([entry("gone")]))[0].clone();
    let rows = [
        ("own none", json!({"type": "none"}), json!({"type": "none"})),
        ("emptied list", emptied, json!({"type": "none"})),
        (
            "auto",
            json!("auto"),
            json!({"type": "auto", "disable_parallel_tool_use": true}),
        ),
    ];
    for (name, choice, want) in rows {
        let mut req = request(From::OpenaiIngress, three(), choice);
        req.provider_extras = Some(json!({"parallel_tool_calls": false}));

        let (sent, _) = send(EgressKind::AnthropicApi, &req);

        assert_eq!(sent.body["tool_choice"], want, "{name}");
        assert!(holds_tools(&sent.body), "{name}");
    }
}

#[test]
fn a_list_counts_once_for_a_request_built_twice_and_never_for_an_excluded_probe() {
    let list = shapes("auto", &json!([entry("a")]))[0].clone();
    for egress in WITHOUT_A_LIST.into_iter().chain([EgressKind::Gemini]) {
        let mut req = request(From::OpenaiIngress, three(), list.clone());
        req.routectl_internal.observation = Some(RequestObservation::new());
        assert_eq!(send(egress, &req).1, 1, "{egress:?}: first attempt");
        assert_eq!(send(egress, &req).1, 0, "{egress:?}: second attempt");
    }
    for egress in [
        EgressKind::AnthropicApi,
        EgressKind::AnthropicApiMantle,
        EgressKind::BedrockInvoke,
    ] {
        let mut probe = request(From::OpenaiIngress, three(), list.clone());
        probe.routectl_internal.background_probe = true;
        let (sent, counted) = send(egress, &probe);
        assert_eq!(counted, 0, "{egress:?}: probe");
        assert!(sent.withheld.is_empty(), "{egress:?}: probe");
    }
}

/// The edit is declared on every egress that writes the choice otherwise than
/// the client did.
#[test]
fn what_becomes_of_a_list_is_declared() {
    let forced = shapes("required", &json!([entry("a")]))[0].clone();
    let auto = shapes("auto", &json!([entry("a")]))[0].clone();
    for egress in WITHOUT_A_LIST {
        let site = if egress == EgressKind::OpenaiResponsesMantle {
            EditSite::AuthSurfaceGate
        } else {
            EditSite::DialectFieldStrip
        };
        for (choice, kind) in [
            (forced.clone(), EditKind::Rewrite),
            (auto.clone(), EditKind::Remove),
        ] {
            let tap = WireTap::admitted();
            let mut req = request(From::OpenaiIngress, three(), choice);
            req.routectl_internal.wire_tap = Some(tap.clone());

            send(egress, &req);

            let sent = tap.take_request();
            let edits = sent.edits(Leg::Request);
            let found: Vec<_> = edits
                .iter()
                .filter(|edit| edit.path() == "/tool_choice")
                .map(|edit| (edit.site(), edit.kind()))
                .collect();
            assert_eq!(found, [(site, kind)], "{egress:?}");
        }
    }
}

/// The body a stub receives from a provider on Bedrock's managed endpoint.
async fn received_on_mantle(egress: EgressKind, req: ChatRequest, stream: bool) -> Value {
    let is_claude = egress == EgressKind::AnthropicApiMantle;
    let server = MockServer::start().await;
    let ok = ResponseTemplate::new(200);
    let answer = match (stream, is_claude) {
        (true, _) => ok.set_body_raw("", "text/event-stream"),
        (false, true) => ok.set_body_json(json!({
            "id": "m", "type": "message", "role": "assistant", "model": CLAUDE,
            "content": [{"type": "text", "text": "ok"}], "stop_reason": "end_turn",
            "usage": {"input_tokens": 1, "output_tokens": 1}})),
        (false, false) => ok.set_body_json(json!({
            "id": "c", "object": "chat.completion", "created": 1, "model": CLAUDE,
            "choices": [{"index": 0, "finish_reason": "stop",
                         "message": {"role": "assistant", "content": "ok"}}]})),
    };
    Mock::given(method("POST"))
        .respond_with(answer)
        .mount(&server)
        .await;
    let provider = mantle_provider_at(egress, &server.uri());
    if stream {
        let mut chunks = provider.stream(req).await.expect("stream opens");
        while chunks.next().await.is_some() {}
    } else {
        provider.complete(req).await.expect("completes");
    }
    let received = server.received_requests().await.expect("recording");
    assert_eq!(received.len(), 1, "{egress:?}: one request");
    serde_json::from_slice(&received[0].body).expect("JSON body")
}

#[tokio::test]
async fn whole_and_streamed_a_list_is_sent_as_the_plain_choice_on_mantle() {
    let of_two = json!([entry("a"), entry("b")]);
    let of_one = json!([entry("b")]);
    // The list, and the choice it stands for.
    let rows = [
        ("required", &of_two, Some(json!("required"))),
        ("required", &of_one, Some(named("b"))),
        ("auto", &of_two, None),
        ("auto", &of_one, None),
    ];
    for egress in [
        EgressKind::AnthropicApiMantle,
        EgressKind::OpenaiCompatMantle,
    ] {
        for (mode, entries, plain) in &rows {
            for list in shapes(mode, entries) {
                for stream in [false, true] {
                    let row = format!("{egress:?} {list} stream={stream}");
                    let listed = request(From::OpenaiIngress, three(), list.clone());
                    let mut plainly = listed.clone();
                    plainly.tool_choice.clone_from(plain);

                    let want = received_on_mantle(egress, plainly, stream).await;
                    let sent = received_on_mantle(egress, listed, stream).await;

                    assert_eq!(sent, want, "{row}");
                    assert_eq!(sent.get("tool_choice").is_some(), plain.is_some(), "{row}");
                    assert!(holds_tools(&sent), "{row}");
                }
            }
        }
    }
}
