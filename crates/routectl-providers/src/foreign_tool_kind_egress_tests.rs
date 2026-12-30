//! Tools that are not functions, on the bodies in Anthropic's format
//! (anthropic-api, its Mantle form, Bedrock Invoke): a Messages client's and a
//! library caller's are sent as written, a Chat or Responses client's are left
//! out whatever their type, with the choice that needs one. Converse counts the
//! same loss once on its own lane.

use routectl_core::wire_check::{EditKind, EditSite, EgressKind, Leg, WireTap};
use routectl_core::{
    ChatRequest, Provider, RequestProvenance, ToolDef, TranslationKey, TranslationReason,
    TranslationReport,
};
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::anthropic_api::{AnthropicApiConfig, AnthropicApiProvider};
use crate::carried_tool_egress_tests::providers_of;

const CLAUDE: &str = "anthropic.claude-sonnet-4-5";
const DROP_CLASS: &str = "builtin_tool_unrepresentable";
const LANES: [(EgressKind, &str); 3] = [
    (EgressKind::AnthropicApi, "anthropic"),
    (EgressKind::AnthropicApiMantle, "anthropic"),
    (EgressKind::BedrockInvoke, "bedrock-invoke"),
];
const FOREIGN_CLIENTS: [RequestProvenance; 2] = [
    RequestProvenance::OpenaiIngress,
    RequestProvenance::ResponsesIngress,
];

fn function(name: &str) -> Value {
    json!({"name": name, "input_schema": {"type": "object", "properties": {}}})
}

fn bash() -> Value {
    json!({"type": "bash_20250124", "name": "bash"})
}

fn file_search() -> Value {
    json!({"type": "file_search", "vector_store_ids": ["sentinel_store"]})
}

fn dated_search() -> Value {
    json!({"type": "web_search_20250305", "name": "web_search"})
}

fn request(from: RequestProvenance, tools: &[Value], choice: Option<Value>) -> ChatRequest {
    let mut req: ChatRequest = serde_json::from_value(json!({
        "model": CLAUDE, "max_tokens": 4096, "tools": tools,
        "messages": [{"role": "user", "content": "hi"}],
    }))
    .expect("a canonical request");
    req.tool_choice = choice;
    req.routectl_internal.provenance = from;
    req
}

fn body(egress: EgressKind, req: &ChatRequest) -> Value {
    providers_of(egress, CLAUDE)[0]
        .normalize_request(req)
        .expect("body assembles")
}

fn drops(lane: &str) -> u64 {
    crate::translation_drop_metrics::translation_drop_snapshot()
        .into_iter()
        .find(|e| e.lane == lane && e.drop_class == DROP_CLASS)
        .map_or(0, |e| e.drop_count)
}

fn withheld(tool_type: &str) -> TranslationReason {
    TranslationReason::HostedToolWithheld(
        TranslationKey::from_tool_type(tool_type).expect("token-shaped"),
    )
}

#[test]
fn a_tool_that_is_no_function_is_sent_only_for_a_client_of_the_same_format() {
    let kinds = [
        ("local shell", json!({"type": "local_shell"})),
        ("file search", file_search()),
        (
            "code interpreter",
            json!({"type": "code_interpreter", "container": {"type": "auto"}}),
        ),
        (
            "unknown kind",
            json!({"type": "future_kind", "note": "caf\u{e9}"}),
        ),
        ("type that is no text", json!({"type": 5, "name": "odd"})),
        ("Anthropic's bash", bash()),
        ("Anthropic's search", dated_search()),
    ];
    for (egress, _) in LANES {
        for (name, tool) in &kinds {
            for from in FOREIGN_CLIENTS {
                let mut req = request(from, &[function("before"), function("after")], None);
                let tools = req.tools.as_mut().expect("tools");
                tools.insert(1, ToolDef::Other(tool.clone()));

                let sent = body(egress, &req);

                let names: Vec<&Value> = sent["tools"]
                    .as_array()
                    .expect("tools")
                    .iter()
                    .map(|tool| &tool["name"])
                    .collect();
                assert_eq!(names, ["before", "after"], "{egress:?} {from:?} {name}");
            }
            for from in [
                RequestProvenance::AnthropicIngress,
                RequestProvenance::Library,
            ] {
                let mut req = request(from, &[], None);
                req.tools = Some(vec![ToolDef::Other(tool.clone())]);

                let sent = body(egress, &req);

                assert_eq!(
                    sent["tools"].to_string(),
                    json!([tool]).to_string(),
                    "{egress:?} {from:?} {name}"
                );
            }
        }
    }
}

#[test]
fn the_loss_is_counted_reported_and_logged_once_and_each_tool_is_declared() {
    let tools = [function("look"), bash(), file_search(), bash()];
    let choice = json!({"type": "file_search"});
    for (egress, lane) in LANES {
        for is_probe in [false, true] {
            // Arrange
            let report = TranslationReport::default();
            let tap = WireTap::admitted();
            let mut req = request(
                RequestProvenance::ResponsesIngress,
                &tools,
                Some(choice.clone()),
            );
            req.routectl_internal.translation_report = Some(report.clone());
            req.routectl_internal.wire_tap = Some(tap.clone());
            req.routectl_internal.background_probe = is_probe;
            let row = format!("{egress:?}, probe {is_probe}");

            // Act
            let before = drops(lane);
            let mut sent = Value::Null;
            let events = routectl_testkit::capture_events(|| sent = body(egress, &req));

            // Assert
            assert_eq!(sent["tools"].as_array().map(Vec::len), Some(1), "{row}");
            assert_eq!(sent["tool_choice"], json!({"type": "auto"}), "{row}");
            assert_eq!(drops(lane) - before, u64::from(!is_probe), "{row}");
            let edits: Vec<(EditKind, String)> = tap
                .take_request()
                .edits(Leg::Request)
                .iter()
                .filter(|e| e.site() == EditSite::HostedToolWithhold)
                .map(|e| (e.kind(), e.path().to_string()))
                .collect();
            let removed = |at: &str| (EditKind::Remove, at.to_string());
            assert_eq!(
                edits,
                [
                    removed("/tools/1"),
                    removed("/tools/2"),
                    removed("/tools/3"),
                    (EditKind::Rewrite, "/tool_choice".to_string()),
                ],
                "{row}"
            );
            let warns: Vec<_> = events
                .iter()
                .filter(|e| e.level == tracing::Level::WARN)
                .collect();
            if is_probe {
                assert!(warns.is_empty(), "{row}: {warns:?}");
                assert!(report.take().is_empty(), "{row}");
                continue;
            }
            assert_eq!(report.take(), [withheld("bash"), withheld("file_search")]);
            assert_eq!(warns.len(), 1, "{row}: {warns:?}");
            assert_eq!(warns[0].field("count"), Some("3"), "{row}");
            assert_eq!(warns[0].field("tool_choice_withheld"), Some("true"));
            let logged = format!("{events:?}");
            for value in ["sentinel_store", "file_search", "bash"] {
                assert!(!logged.contains(value), "{row}: {logged}");
            }
        }
    }
}

/// Gemini is not asked: it declares a tool that has a name as a function.
#[test]
fn the_warning_names_the_openai_format_that_is_sent_the_tool() {
    let openai_formats = [
        EgressKind::OpenaiCompat,
        EgressKind::OpenaiCompatMantle,
        EgressKind::OpenaiResponses,
        EgressKind::OpenaiResponsesMantle,
    ];
    for from in FOREIGN_CLIENTS {
        for tool in [file_search(), json!({"type": "local_shell"}), bash()] {
            let mut req = request(from, &[], None);
            let td = ToolDef::Other(tool);
            req.tools = Some(vec![td.clone()]);

            let carrying: Vec<&str> = openai_formats
                .into_iter()
                .filter(|egress| crate::egress_carries_tool(*egress, CLAUDE, &req, &td))
                .map(EgressKind::label)
                .collect();
            assert_eq!(carrying, ["openai-responses"], "{from:?} {td:?}");

            let remedy = format!(
                "route the request to an {} provider that is not on Bedrock Mantle",
                carrying[0]
            );
            for (egress, _) in LANES {
                let row = format!("{egress:?} {from:?} {td:?}");
                let events = routectl_testkit::capture_events(|| {
                    body(egress, &req);
                });
                let warns: Vec<&str> = events
                    .iter()
                    .filter(|e| e.level == tracing::Level::WARN)
                    .map(|e| e.message.as_str())
                    .collect();
                assert_eq!(warns.len(), 1, "{row}: {warns:?}");
                let opening = "anthropic-shaped egress: tool that is no function withheld";
                assert!(warns[0].starts_with(opening), "{row}: {warns:?}");
                assert!(warns[0].ends_with(&remedy), "{row}: {warns:?}");
            }
        }
    }
}

/// Converse writes such tools through the shared Anthropic code, which must not
/// count them a second time.
#[test]
fn converse_counts_the_loss_once_and_on_its_lane_alone() {
    let req = request(
        RequestProvenance::ResponsesIngress,
        &[function("look"), bash()],
        None,
    );
    let count = || ["bedrock-converse", "anthropic", "bedrock-invoke"].map(drops);

    let before = count();
    let _ = body(EgressKind::BedrockConverse, &req);
    let after = count();

    assert_eq!(after[0] - before[0], 1);
    assert_eq!(after[1..], before[1..]);
}

#[test]
fn a_choice_that_needs_a_left_out_tool_forces_nothing() {
    let auto = || json!({"type": "auto"});
    let named = |name: &str| json!({"type": "tool", "name": name});
    let look = || function("look");
    let rows = [
        ("by type", json!({"type": "file_search"}), look(), auto()),
        ("by name", named("bash"), look(), auto()),
        (
            "by function name",
            json!({"type": "function", "function": {"name": "bash"}}),
            look(),
            auto(),
        ),
        ("by bare name", json!("bash"), look(), auto()),
        (
            "some call, no tool left",
            json!("required"),
            bash(),
            Value::Null,
        ),
        (
            "some call, Anthropic's word",
            json!({"type": "any"}),
            bash(),
            Value::Null,
        ),
        ("by name, no tool left", named("bash"), bash(), Value::Null),
        ("auto, no tool left", json!("auto"), bash(), Value::Null),
        (
            "a function of that name",
            named("bash"),
            function("bash"),
            named("bash"),
        ),
        ("another function", named("look"), look(), named("look")),
        (
            "some call, a function left",
            json!("required"),
            look(),
            json!({"type": "any"}),
        ),
    ];
    for (egress, _) in LANES {
        for from in FOREIGN_CLIENTS {
            for (name, choice, other, want) in &rows {
                // Arrange
                let tools = [bash(), file_search(), other.clone()];
                let mut req = request(from, &tools, Some(choice.clone()));
                req.reasoning = serde_json::from_value(json!({"effort": "high"})).expect("effort");
                let row = format!("{egress:?} {from:?} {name}");

                // Act
                let sent = body(egress, &req);

                // Assert
                assert_eq!(sent["tool_choice"], *want, "{row}: {sent}");
                let is_forced = matches!(want["type"].as_str(), Some("any" | "tool"));
                assert_eq!(
                    sent.get("thinking").is_none(),
                    is_forced,
                    "{row}: thinking goes only for a choice that is sent: {sent}"
                );
                let is_lost = !is_forced && *choice != json!("auto");
                assert_eq!(
                    crate::egress_withholds_choice(egress, CLAUDE, &req),
                    is_lost,
                    "{row}: the router's answer"
                );
            }
        }
    }
}

/// The search routectl writes for Claude is told apart from a client's tool
/// that reads the same, wherever that one stands.
#[test]
fn a_converted_search_is_sent_and_a_clients_look_alike_is_not() {
    let hosted = || json!({"type": "web_search"});
    let marked = || {
        let mut tool = dated_search();
        tool["max_uses"] = json!(7);
        tool
    };
    for (name, tools) in [
        ("alone", vec![hosted()]),
        ("look-alike first", vec![dated_search(), hosted()]),
        ("look-alike last", vec![hosted(), dated_search()]),
        ("own settings first", vec![marked(), bash(), hosted()]),
        ("two searches", vec![bash(), hosted(), hosted(), marked()]),
    ] {
        for (choice, want) in [
            (None, Value::Null),
            (
                Some(json!({"type": "web_search"})),
                json!({"type": "tool", "name": "web_search"}),
            ),
            (Some(json!("required")), json!({"type": "any"})),
        ] {
            let req = request(RequestProvenance::ResponsesIngress, &tools, choice.clone());

            let sent = body(EgressKind::AnthropicApi, &req);

            assert_eq!(sent["tools"], json!([dated_search()]), "{name} {choice:?}");
            assert_eq!(sent["tool_choice"], want, "{name} {choice:?}");
        }
    }
}

#[test]
fn a_chat_clients_search_option_is_sent_beside_its_left_out_look_alike() {
    let mut req = request(RequestProvenance::OpenaiIngress, &[bash()], None);
    routectl_core::tool_def::offer_chat_search(&mut req, &serde_json::Map::new());

    let sent = body(EgressKind::AnthropicApi, &req);

    assert_eq!(sent["tools"], json!([dated_search()]));
}

#[tokio::test]
async fn a_token_count_leaves_out_what_the_turn_leaves_out() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages/count_tokens"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"input_tokens": 3})))
        .mount(&server)
        .await;
    let mut cfg = AnthropicApiConfig::new("anthropic:test", "k");
    cfg.base_url = server.uri();
    let provider = AnthropicApiProvider::new(cfg);
    let req = |from| request(from, &[function("look"), bash()], Some(json!("bash")));

    // Act
    for from in [
        RequestProvenance::ResponsesIngress,
        RequestProvenance::AnthropicIngress,
    ] {
        provider.count_tokens(req(from)).await.expect("counts");
    }

    // Assert
    let received = server.received_requests().await.expect("recording");
    let sent: Vec<Value> = received
        .iter()
        .map(|r| serde_json::from_slice(&r.body).expect("a JSON body"))
        .collect();
    assert_eq!(sent[0]["tools"], json!([function("look")]));
    assert_eq!(sent[0]["tool_choice"], json!({"type": "auto"}));
    assert_eq!(sent[1]["tools"], json!([function("look"), bash()]));
    assert_eq!(
        sent[1]["tool_choice"],
        json!({"type": "tool", "name": "bash"})
    );
}
