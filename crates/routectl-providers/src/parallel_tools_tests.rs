//! What each egress does with a one-call-at-a-time request at the edges: no
//! tools on the wire, a choice that forbids or forces a tool, no choice, and
//! a choice the egress itself drops. Bodies are compared with the same
//! request without the setting.

use std::sync::Arc;

use routectl_core::wire_check::{EditKind, EditSite, LaneClass, Leg, WireTap, diff};
use routectl_core::{
    ChatRequest, CustomTool, Message, MessageContent, Provider, RequestProvenance as From, Role,
    ToolDef, TranslationReport,
};
use serde_json::{Value, json};

use super::parallel_calls_allowed;
use crate::bedrock::{BedrockApiShape, BedrockConfig, BedrockCreds};
use crate::openai_responses::AuthKind;
use crate::translation_drop_metrics::translation_drop_snapshot;

const LOST: &str = "one_tool_call_not_carried";
const SETTING_IN_EXTRAS: &str = "/parallel_tool_calls";
const SETTING_IN_CHOICE: &str = "/tool_choice/disable_parallel_tool_use";

// ---------------------------------------------------------------------------
// Requests
// ---------------------------------------------------------------------------

fn function_tool(name: &str) -> ToolDef {
    let tool = json!({"name": name, "input_schema": {"type": "object"}});
    ToolDef::Custom(serde_json::from_value::<CustomTool>(tool).expect("a custom tool"))
}

/// A freeform tool only the Responses wire defines.
fn freeform_tool() -> ToolDef {
    ToolDef::Other(json!({"type": "custom", "name": "patch"}))
}

/// A hosted tool with no function name, which Gemini cannot declare.
fn hosted_tool() -> ToolDef {
    ToolDef::Other(json!({"type": "web_search"}))
}

fn request(from: From, tools: Vec<ToolDef>, tool_choice: Option<Value>) -> ChatRequest {
    let mut req = ChatRequest {
        model: "m".into(),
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
        max_tokens: Some(64),
        tools: (!tools.is_empty()).then_some(tools),
        tool_choice,
        ..Default::default()
    };
    req.routectl_internal.provenance = from;
    req
}

/// `req` with the setting written the way its client writes it.
fn with_setting(req: &ChatRequest, one_call: &Value) -> ChatRequest {
    let mut req = req.clone();
    if req.routectl_internal.provenance == From::AnthropicIngress {
        let choice = req
            .tool_choice
            .get_or_insert_with(|| json!({"type": "auto"}));
        choice["disable_parallel_tool_use"] = one_call.clone();
    } else {
        let parallel = one_call
            .as_bool()
            .map_or(one_call.clone(), |one| json!(!one));
        req.provider_extras = Some(json!({"parallel_tool_calls": parallel}));
    }
    req
}

fn with_operator_value(mut req: ChatRequest, parallel: impl Into<Value>) -> ChatRequest {
    let parallel: Value = parallel.into();
    let layer = json!({ "parallel_tool_calls": parallel });
    req.provider_extras = Some(layer.clone());
    req.routectl_internal.operator_payload_extras = Some(Arc::new(layer));
    req
}

// ---------------------------------------------------------------------------
// Lanes
// ---------------------------------------------------------------------------

fn bedrock(api_shape: BedrockApiShape) -> BedrockConfig {
    BedrockConfig {
        id: "p".into(),
        region: "us-west-2".into(),
        model_id: "anthropic.claude-sonnet-4-5".into(),
        api_shape,
        creds: BedrockCreds::BearerKey { key: "k".into() },
        user_agent: None,
        header_extras: Vec::new(),
    }
}

fn mantle_auth() -> crate::mantle::MantleAuth {
    let creds = BedrockCreds::BearerKey { key: "k".into() };
    let resolved = crate::bedrock::auth::resolve(&creds, "us-west-2");
    crate::mantle::MantleAuth {
        region: "us-west-2".into(),
        creds: futures::executor::block_on(resolved).expect("bearer creds"),
    }
}

#[derive(Clone, Copy, Debug)]
enum Lane {
    Anthropic,
    AnthropicMantle,
    Invoke,
    Chat,
    ChatMantle,
    Responses,
    ResponsesChatgptOauth,
    ResponsesMantle,
    Converse,
    Gemini,
}

impl Lane {
    const fn token(self) -> &'static str {
        match self {
            Self::Anthropic | Self::AnthropicMantle => "anthropic",
            Self::Invoke => "bedrock-invoke",
            Self::Chat | Self::ChatMantle => "openai-compat",
            Self::Responses | Self::ResponsesChatgptOauth | Self::ResponsesMantle => {
                "openai-responses"
            }
            Self::Converse => "bedrock-converse",
            Self::Gemini => "gemini",
        }
    }

    fn body(self, req: &ChatRequest) -> Value {
        match self {
            Self::Anthropic | Self::AnthropicMantle => {
                let mantle = matches!(self, Self::AnthropicMantle);
                crate::anthropic_api::request::normalize("p", req, false, None, false, true, mantle)
            }
            Self::Chat | Self::ChatMantle => {
                let mut cfg = crate::openai_compat::OpenAiCompatConfig::new(
                    "p",
                    "https://example.invalid/v1",
                    "k",
                );
                cfg.mantle = matches!(self, Self::ChatMantle).then(mantle_auth);
                crate::openai_compat::OpenAiCompatProvider::new(cfg).normalize_request(req)
            }
            Self::Responses | Self::ResponsesChatgptOauth | Self::ResponsesMantle => {
                let mut cfg = crate::openai_responses::OpenAiResponsesConfig::new("p", "k");
                cfg.auth_kind = match self {
                    Self::ResponsesChatgptOauth => AuthKind::ChatgptOauth,
                    Self::ResponsesMantle => AuthKind::BedrockMantle,
                    _ => AuthKind::ApiKey,
                };
                cfg.persist_cookie_jar = false;
                let scratch = tempfile::tempdir().expect("cookie scratch");
                crate::openai_responses::OpenAiResponsesProvider::new_with_cookie_path_for_tests(
                    cfg,
                    scratch.path().join("cookies.json"),
                )
                .normalize_request(req)
            }
            Self::Invoke => {
                crate::bedrock::invoke::normalize_request(&bedrock(BedrockApiShape::Invoke), req)
            }
            Self::Converse => crate::bedrock::converse::normalize_request(
                &bedrock(BedrockApiShape::Converse),
                req,
            ),
            Self::Gemini => {
                let cfg = crate::gemini::GeminiConfig::new("p", "k");
                crate::gemini::GeminiProvider::new(cfg).normalize_request(req)
            }
        }
        .expect("the request still goes out")
    }

    fn drops(self, class: &str) -> u64 {
        translation_drop_snapshot()
            .into_iter()
            .find(|e| e.lane == self.token() && e.drop_class == class)
            .map_or(0, |e| e.drop_count)
    }
}

/// What one translation did: the body, the count per class of interest, the
/// capabilities it told the router the body went out without, and the
/// declared edits of the setting.
struct Sent {
    body: Value,
    withheld: Vec<String>,
    lost: u64,
    foreign: u64,
    edits: Vec<(EditSite, String, EditKind)>,
    findings: Vec<String>,
}

fn send(lane: Lane, req: &ChatRequest) -> Sent {
    let mut req = req.clone();
    let tap = WireTap::admitted();
    req.routectl_internal.wire_tap = Some(tap.clone());
    let report = TranslationReport::default();
    req.routectl_internal.translation_report = Some(report.clone());
    let before = (lane.drops(LOST), lane.drops("foreign_dialect_extra"));
    let body = lane.body(&req);
    let after = (lane.drops(LOST), lane.drops("foreign_dialect_extra"));
    let declared = tap.take_request().edits(Leg::Request).to_vec();
    let extras = req.provider_extras.clone().unwrap_or(json!({}));
    Sent {
        withheld: report
            .take_withheld_capabilities()
            .iter()
            .map(|key| key.as_str().to_string())
            .collect(),
        lost: after.0 - before.0,
        foreign: after.1 - before.1,
        findings: diff(&extras, &body, LaneClass::Translation, &declared)
            .findings
            .iter()
            .map(|f| f.path.as_str().to_string())
            .collect(),
        edits: declared
            .iter()
            .filter(|e| [SETTING_IN_EXTRAS, SETTING_IN_CHOICE].contains(&e.path()))
            .map(|e| (e.site(), e.path().to_string(), e.kind()))
            .collect(),
        body,
    }
}

fn projected(path: &str, kind: EditKind) -> Vec<(EditSite, String, EditKind)> {
    vec![(EditSite::ParallelToolCallsProjection, path.into(), kind)]
}

/// The declaration that `from`'s form of the setting left the request.
fn removed(from: From) -> Vec<(EditSite, String, EditKind)> {
    let path = if from == From::AnthropicIngress {
        SETTING_IN_CHOICE
    } else {
        SETTING_IN_EXTRAS
    };
    projected(path, EditKind::Remove)
}

// ---------------------------------------------------------------------------
// The reader
// ---------------------------------------------------------------------------

#[test]
fn the_choice_is_read_from_either_form_and_one_call_wins_a_disagreement() {
    let rows = [
        ("neither form", None, None, None),
        ("extras false", Some(json!(false)), None, Some(false)),
        ("extras true", Some(json!(true)), None, Some(true)),
        ("choice disables", None, Some(json!(true)), Some(false)),
        ("choice allows", None, Some(json!(false)), Some(true)),
        (
            "only extras ask for one",
            Some(json!(false)),
            Some(json!(false)),
            Some(false),
        ),
        (
            "only the choice asks for one",
            Some(json!(true)),
            Some(json!(true)),
            Some(false),
        ),
        ("extras null", Some(json!(null)), None, None),
        ("extras string", Some(json!("false")), None, None),
        ("choice number", None, Some(json!(1)), None),
        (
            "extras string beside a choice",
            Some(json!("no")),
            Some(json!(true)),
            Some(false),
        ),
    ];
    for (name, extras, disable, want) in rows {
        // Arrange
        let mut req = request(From::Library, vec![], None);
        req.provider_extras = extras.map(|v| json!({"parallel_tool_calls": v}));
        req.tool_choice = disable.map(|v| json!({"type": "auto", "disable_parallel_tool_use": v}));

        // Act / Assert
        assert_eq!(parallel_calls_allowed(&req), want, "{name}");
    }
}

#[test]
fn an_operator_value_wins_only_while_the_request_still_carries_it() {
    // Arrange
    let client = with_setting(&request(From::AnthropicIngress, vec![], None), &json!(true));
    let overridden = with_operator_value(client, true);
    let mut undone = overridden.clone();
    undone.provider_extras = None;

    // Act / Assert
    assert_eq!(parallel_calls_allowed(&overridden), Some(true));
    assert_eq!(parallel_calls_allowed(&undone), Some(false));
}

// ---------------------------------------------------------------------------
// Converse and Gemini: the setting is not carried
// ---------------------------------------------------------------------------

/// The request shapes whose tools the model can still call on both lanes.
fn callable(from: From) -> Vec<(&'static str, ChatRequest)> {
    let anthropic = from == From::AnthropicIngress;
    let named = if anthropic {
        json!({"type": "tool", "name": "lookup"})
    } else {
        json!({"type": "function", "function": {"name": "lookup"}})
    };
    let any = if anthropic {
        json!({"type": "any"})
    } else {
        json!("required")
    };
    let tool = || vec![function_tool("lookup")];
    vec![
        ("no tool choice", request(from, tool(), None)),
        ("any tool forced", request(from, tool(), Some(any))),
        ("named tool forced", request(from, tool(), Some(named))),
        (
            "choice names a tool that is dropped",
            request(
                from,
                vec![function_tool("lookup"), hosted_tool()],
                Some(json!({"type": "web_search"})),
            ),
        ),
    ]
}

const CLIENTS: [From; 3] = [
    From::AnthropicIngress,
    From::OpenaiIngress,
    From::ResponsesIngress,
];

#[test]
fn a_one_call_request_goes_out_unchanged_and_counts_once_where_it_is_not_carried() {
    for lane in [Lane::Converse, Lane::Gemini] {
        for from in CLIENTS {
            for (shape, plain) in callable(from) {
                // Arrange
                let name = format!("{from:?} -> {lane:?}, {shape}");
                let unstated = send(lane, &plain);

                // Act
                let sent = send(lane, &with_setting(&plain, &json!(true)));

                // Assert
                let mut want = unstated.body;
                if matches!(lane, Lane::Gemini)
                    && from == From::AnthropicIngress
                    && plain.tool_choice.is_none()
                {
                    // The setting has no home but a written `auto` choice.
                    want["toolConfig"] = json!({"functionCallingConfig": {"mode": "AUTO"}});
                }
                if matches!(lane, Lane::Converse)
                    && from == From::AnthropicIngress
                    && plain.tool_choice.is_none()
                {
                    want["toolConfig"]["toolChoice"] = json!({"auto": {}});
                }
                assert_eq!(sent.body, want, "{name}");
                assert_eq!((sent.lost, sent.foreign), (1, 0), "{name}: counts");
                assert_eq!(unstated.lost, 0, "{name}: control count");
                assert_eq!(sent.edits, removed(from), "{name}: declared");
                assert_eq!(sent.findings, [""; 0], "{name}: findings");
            }
        }
    }
}

#[test]
fn both_forms_on_one_request_count_one_loss_and_declare_each_form() {
    for lane in [Lane::Converse, Lane::Gemini] {
        // Arrange
        let choice = json!({"type": "auto", "disable_parallel_tool_use": true});
        let req = request(
            From::OpenaiIngress,
            vec![function_tool("lookup")],
            Some(choice),
        );
        let req = with_setting(&req, &json!(true));

        // Act
        let sent = send(lane, &req);

        // Assert
        let forms = [
            removed(From::OpenaiIngress),
            removed(From::AnthropicIngress),
        ]
        .concat();
        assert_eq!((sent.lost, sent.edits), (1, forms), "{lane:?}");
    }
}

#[test]
fn nothing_is_counted_where_no_second_call_can_be_lost() {
    let one_call = json!(true);
    let tool = || vec![function_tool("lookup")];
    let chat = |tools, choice| request(From::OpenaiIngress, tools, choice);
    let rows = [
        ("no tools", with_setting(&chat(vec![], None), &one_call)),
        (
            "tools forbidden",
            with_setting(&chat(tool(), Some(json!("none"))), &one_call),
        ),
        (
            "every tool dropped",
            with_setting(&chat(vec![hosted_tool()], None), &one_call),
        ),
        (
            "several calls allowed",
            with_setting(&chat(tool(), None), &json!(false)),
        ),
    ];
    for lane in [Lane::Converse, Lane::Gemini] {
        for (shape, req) in &rows {
            // Act
            let sent = send(lane, req);

            // Assert
            assert_eq!((sent.lost, sent.foreign), (0, 0), "{lane:?}, {shape}");
            assert_eq!(
                sent.edits,
                removed(From::OpenaiIngress),
                "{lane:?}, {shape}"
            );
        }
    }
}

/// Converse offers a reserved placeholder tool for a transcript that holds a
/// tool result; it is not one of the client's.
#[test]
fn the_reserved_history_tool_alone_is_no_loss_on_converse() {
    // Arrange
    let mut req = request(From::OpenaiIngress, vec![], None);
    let base = req.messages[0].clone();
    let call = json!({"id": "c1", "type": "function",
                      "function": {"name": "lookup", "arguments": "{}"}});
    req.messages = vec![
        base.clone(),
        Message {
            role: Role::Assistant,
            content: MessageContent::Null,
            tool_calls: Some(vec![call]),
            ..base.clone()
        },
        Message {
            role: Role::Tool,
            tool_call_id: Some("c1".into()),
            ..base
        },
    ]
    .into();

    // Act
    let sent = send(Lane::Converse, &with_setting(&req, &json!(true)));

    // Assert
    let tools = sent.body["toolConfig"]["tools"].as_array().map(Vec::len);
    assert_eq!((tools, sent.lost), (Some(1), 0), "{}", sent.body);
}

/// An Anthropic-defined tool rides the Converse field bag, with no
/// `toolConfig` beside it.
#[test]
fn a_tool_in_the_field_bag_alone_still_counts_the_loss_on_converse() {
    // Arrange
    let bash = ToolDef::Other(json!({"type": "bash_20250124", "name": "bash"}));
    let req = request(From::AnthropicIngress, vec![bash], None);

    // Act
    let sent = send(Lane::Converse, &with_setting(&req, &json!(true)));

    // Assert
    assert!(sent.body.get("toolConfig").is_none(), "{}", sent.body);
    assert_eq!(sent.lost, 1, "{}", sent.body);
}

/// A non-boolean value is no choice: it stays another format's extra.
#[test]
fn a_non_boolean_setting_is_no_choice() {
    let req = request(From::ResponsesIngress, vec![function_tool("lookup")], None);
    let stated = with_setting(&req, &json!("yes"));
    for lane in [Lane::Chat, Lane::Converse, Lane::Gemini] {
        // Act
        let sent = send(lane, &stated);

        // Assert
        assert_eq!(sent.body, send(lane, &req).body, "{lane:?}");
        assert_eq!(sent.lost, 0, "{lane:?}");
    }
    for lane in [Lane::Chat, Lane::Converse] {
        assert_eq!(send(lane, &stated).foreign, 1, "{lane:?}");
    }
}

// ---------------------------------------------------------------------------
// Chat and Responses: the setting is carried
// ---------------------------------------------------------------------------

/// One request shape and whether Chat gets `parallel_tool_calls: false`.
fn carried_rows() -> Vec<(&'static str, ChatRequest, bool)> {
    let responses = From::ResponsesIngress;
    let tool = || vec![function_tool("lookup")];
    let named = json!({"type": "function", "function": {"name": "lookup"}});
    vec![
        ("no tool choice", request(responses, tool(), None), true),
        (
            "any forced",
            request(responses, tool(), Some(json!("required"))),
            true,
        ),
        (
            "named forced",
            request(responses, tool(), Some(named)),
            true,
        ),
        (
            "choice shape dropped",
            request(responses, tool(), Some(json!({"type": "web_search"}))),
            true,
        ),
        (
            "freeform choice",
            request(
                responses,
                vec![function_tool("lookup"), freeform_tool()],
                Some(json!({"type": "custom", "name": "patch"})),
            ),
            true,
        ),
        ("no tools", request(responses, vec![], None), false),
        (
            "tools forbidden",
            request(responses, tool(), Some(json!("none"))),
            false,
        ),
    ]
}

#[test]
fn chat_gets_one_call_whenever_a_tool_can_be_called() {
    for (shape, plain, sends) in carried_rows() {
        // Arrange
        let mut want = send(Lane::Chat, &plain).body;
        if sends {
            want["parallel_tool_calls"] = json!(false);
        }

        // Act
        let sent = send(Lane::Chat, &with_setting(&plain, &json!(true)));

        // Assert
        assert_eq!(sent.body, want, "{shape}");
        assert_eq!((sent.lost, sent.foreign), (0, 0), "{shape}: counts");
        let edits = if sends {
            vec![]
        } else {
            removed(From::ResponsesIngress)
        };
        assert_eq!(sent.edits, edits, "{shape}: declared");
        assert_eq!(sent.findings, [""; 0], "{shape}: findings");
    }
}

#[test]
fn chat_declares_the_field_it_adds_for_a_messages_client() {
    // Arrange
    let plain = request(
        From::AnthropicIngress,
        vec![function_tool("lookup")],
        Some(json!({"type": "any"})),
    );

    // Act
    let sent = send(Lane::Chat, &with_setting(&plain, &json!(true)));

    // Assert
    assert_eq!(sent.body["parallel_tool_calls"], false, "{}", sent.body);
    assert_eq!(sent.edits, projected(SETTING_IN_EXTRAS, EditKind::Add));
}

#[test]
fn a_chat_client_own_field_is_forwarded_even_without_tools() {
    for (one_call, field) in [(json!(true), json!(false)), (json!(false), json!(true))] {
        // Arrange
        let req = request(From::OpenaiIngress, vec![], None);

        // Act
        let sent = send(Lane::Chat, &with_setting(&req, &one_call));

        // Assert
        assert_eq!(sent.body["parallel_tool_calls"], field, "{}", sent.body);
        assert_eq!(sent.edits, []);
    }
}

#[test]
fn responses_gets_one_call_whatever_the_tools_and_the_tool_choice() {
    for (shape, mut plain, _) in carried_rows() {
        for from in CLIENTS {
            // Arrange
            plain.routectl_internal.provenance = from;
            if from == From::AnthropicIngress
                && plain.tool_choice.as_ref().is_some_and(Value::is_string)
            {
                continue;
            }
            let stated = with_setting(&plain, &json!(true));

            // Act
            let sent = send(Lane::Responses, &stated);

            // Assert
            let mut want = send(Lane::Responses, &plain).body;
            assert_eq!(want["parallel_tool_calls"], true, "{shape}: the default");
            want["parallel_tool_calls"] = json!(false);
            if from == From::AnthropicIngress && plain.tool_choice.is_none() {
                want["tool_choice"] = json!("auto");
            }
            assert_eq!(sent.body, want, "{from:?}, {shape}");
            assert_eq!((sent.lost, sent.foreign), (0, 0), "{from:?}, {shape}");
            let edits = if from == From::AnthropicIngress {
                projected(SETTING_IN_EXTRAS, EditKind::Add)
            } else {
                vec![]
            };
            assert_eq!(sent.edits, edits, "{from:?}, {shape}: declared");
        }
    }
}

#[test]
fn an_operator_value_replaces_the_client_choice_where_it_is_carried() {
    for lane in [Lane::Chat, Lane::Responses] {
        for from in CLIENTS {
            // Arrange
            let client = with_setting(
                &request(from, vec![function_tool("lookup")], None),
                &json!(true),
            );

            // Act
            let sent = send(lane, &with_operator_value(client, true));

            // Assert
            assert_eq!(
                sent.body["parallel_tool_calls"], true,
                "{from:?} -> {lane:?}: {}",
                sent.body
            );
        }
    }
}

/// The Chat freeform tool these requests force.
fn chat_freeform() -> Value {
    json!({"type": "custom", "custom": {"name": "patch"}})
}

/// A Chat client that forces its freeform tool, one call at a time, beside
/// `others`.
fn forcing_freeform(mut others: Vec<ToolDef>) -> ChatRequest {
    others.push(ToolDef::Other(chat_freeform()));
    let req = request(From::OpenaiIngress, others, Some(chat_freeform()));
    with_setting(&req, &json!(true))
}

const TOOL_MEMBERS: [&str; 4] = ["tools", "toolConfig", "tool_choice", "parallel_tool_calls"];

/// The members of `body` that say which tools the model may call and how.
fn tool_members(body: &Value) -> Value {
    let present = TOOL_MEMBERS
        .iter()
        .filter_map(|key| Some(((*key).to_string(), body.get(key)?.clone())));
    Value::Object(present.collect())
}

/// The setting is read from the client's own request, so it survives a
/// forced choice withheld with the tool it names. An Anthropic-shaped body
/// needs a choice to carry it, so `auto` takes the withheld one's place; the
/// others leave the choice out.
#[test]
fn a_forced_chat_freeform_choice_keeps_the_one_call_setting() {
    let anthropic = json!({
        "tools": [{"name": "lookup", "input_schema": {"type": "object"}}],
        "tool_choice": {"type": "auto", "disable_parallel_tool_use": true}
    });
    let responses = json!({
        "tools": [{"type": "function", "name": "lookup", "parameters": {"type": "object"}}],
        "parallel_tool_calls": false
    });
    let chat = json!({
        "tools": [
            {"type": "function",
             "function": {"name": "lookup", "parameters": {"type": "object"}}},
            chat_freeform()
        ],
        "parallel_tool_calls": false
    });
    let rows = [
        (Lane::Anthropic, &anthropic),
        (Lane::Invoke, &anthropic),
        (Lane::Responses, &responses),
        (Lane::ResponsesChatgptOauth, &responses),
        (Lane::ResponsesMantle, &responses),
        (Lane::Chat, &chat),
    ];
    let req = forcing_freeform(vec![function_tool("lookup")]);
    for (lane, want) in rows {
        // Act
        let body = send(lane, &req).body;

        // Assert
        assert_eq!(&tool_members(&body), want, "{lane:?}");
    }
}

/// With the freeform tool gone no tool is left to limit. Responses always
/// sends the field, and a Chat upstream is sent the freeform tool itself.
#[test]
fn a_forced_chat_freeform_tool_alone_leaves_no_one_call_setting_without_a_tool() {
    let anthropic = json!({"tools": []});
    let responses = json!({"parallel_tool_calls": false});
    let chat = json!({"tools": [chat_freeform()], "parallel_tool_calls": false});
    let rows = [
        (Lane::Anthropic, &anthropic),
        (Lane::Invoke, &anthropic),
        (Lane::Responses, &responses),
        (Lane::ResponsesChatgptOauth, &responses),
        (Lane::ResponsesMantle, &responses),
        (Lane::Chat, &chat),
    ];
    let req = forcing_freeform(vec![]);
    for (lane, want) in rows {
        // Act
        let body = send(lane, &req).body;

        // Assert
        assert_eq!(&tool_members(&body), want, "{lane:?}");
    }
}

#[test]
fn a_withheld_freeform_tool_counts_a_lost_setting_only_beside_a_callable_tool() {
    for lane in [Lane::Converse, Lane::Gemini] {
        for (others, lost) in [(vec![function_tool("lookup")], 1), (vec![], 0)] {
            // Arrange
            let req = forcing_freeform(others);

            // Act
            let sent = send(lane, &req);

            // Assert
            let offers = ["toolConfig", "tools"]
                .iter()
                .any(|key| sent.body.get(key).is_some());
            assert_eq!(
                (offers, sent.lost),
                (lost == 1, lost),
                "{lane:?}: {}",
                sent.body
            );
            assert_eq!(sent.edits, removed(From::OpenaiIngress), "{lane:?}");
        }
    }
}

const EVERY_LANE: [Lane; 10] = [
    Lane::Anthropic,
    Lane::AnthropicMantle,
    Lane::Invoke,
    Lane::Chat,
    Lane::ChatMantle,
    Lane::Responses,
    Lane::ResponsesChatgptOauth,
    Lane::ResponsesMantle,
    Lane::Converse,
    Lane::Gemini,
];

const fn carries_freeform(lane: Lane) -> bool {
    matches!(lane, Lane::Responses | Lane::ResponsesChatgptOauth)
}

/// The members `lane` sends for a Responses client's one-call request with a
/// freeform tool, beside a function when `function`, that demands a call
/// when `demanded`.
fn freeform_members(lane: Lane, function: bool, demanded: bool) -> Value {
    let schema = json!({"type": "object"});
    let mut want = json!({});
    match lane {
        Lane::Anthropic | Lane::AnthropicMantle | Lane::Invoke => {
            want["tools"] = json!([]);
            if function {
                let choice = if demanded { "any" } else { "auto" };
                want["tools"] = json!([{"name": "lookup", "input_schema": schema}]);
                want["tool_choice"] = json!({"type": choice, "disable_parallel_tool_use": true});
            }
        }
        Lane::Chat | Lane::ChatMantle => {
            if function {
                want["tools"] = json!([{"type": "function",
                    "function": {"name": "lookup", "parameters": schema}}]);
                want["parallel_tool_calls"] = json!(false);
            }
            if function && demanded {
                want["tool_choice"] = json!("required");
            }
        }
        Lane::Responses | Lane::ResponsesChatgptOauth | Lane::ResponsesMantle => {
            let own = json!({"type": "function", "name": "lookup", "parameters": schema});
            let freeform = json!({"type": "custom", "name": "patch"});
            let tools: Vec<Value> = [(function, own), (carries_freeform(lane), freeform)]
                .into_iter()
                .filter_map(|(sent, tool)| sent.then_some(tool))
                .collect();
            if demanded && !tools.is_empty() {
                want["tool_choice"] = json!("required");
            }
            if !tools.is_empty() {
                want["tools"] = json!(tools);
            }
            want["parallel_tool_calls"] = json!(false);
        }
        Lane::Converse => {
            if function {
                want["toolConfig"]["tools"] = json!([{"toolSpec":
                    {"name": "lookup", "inputSchema": {"json": schema}}}]);
            }
            if function && demanded {
                want["toolConfig"]["toolChoice"] = json!({"any": {}});
            }
        }
        Lane::Gemini => {
            if function {
                want["tools"] = json!([{"functionDeclarations":
                    [{"name": "lookup", "parameters": {"type": "OBJECT"}}]}]);
            }
            if function && demanded {
                want["toolConfig"] = json!({"functionCallingConfig": {"mode": "ANY"}});
            }
        }
    }
    want
}

/// Where the freeform tool is left out and no other is offered, there is no
/// call to limit: nothing is added for the setting and nothing is lost.
#[test]
fn a_responses_client_with_a_freeform_tool_gets_one_call_only_where_a_tool_is_left() {
    for lane in EVERY_LANE {
        for function in [false, true] {
            for demanded in [false, true] {
                // Arrange
                let mut tools = vec![freeform_tool()];
                if function {
                    tools.insert(0, function_tool("lookup"));
                }
                let choice = demanded.then(|| json!("required"));
                let req = request(From::ResponsesIngress, tools, choice);

                // Act
                let sent = send(lane, &with_setting(&req, &json!(true)));

                // Assert
                let row = format!("{lane:?}, function {function}, demanded {demanded}");
                let want = freeform_members(lane, function, demanded);
                assert_eq!(tool_members(&sent.body), want, "{row}");
                let lost = function && matches!(lane, Lane::Converse | Lane::Gemini);
                assert_eq!(sent.lost, u64::from(lost), "{row}: count");
            }
        }
    }
}

/// The router learns about forced choices from replies to bodies that forced
/// one, so a choice added to carry the setting must neither pass for a
/// forced one nor hide that the client's was left out.
#[test]
fn the_setting_changes_nothing_the_router_is_told_about_a_forced_choice() {
    let both = || vec![function_tool("lookup"), freeform_tool()];
    let named = json!({"type": "custom", "name": "patch"});
    for lane in EVERY_LANE {
        let left_out = !carries_freeform(lane);
        let rows = [
            ("no choice", both(), None, false),
            ("a sent choice", both(), Some(json!("required")), false),
            ("a left-out choice", both(), Some(named.clone()), left_out),
            (
                "a demand with no tool left",
                vec![freeform_tool()],
                Some(json!("required")),
                left_out,
            ),
        ];
        for (shape, tools, choice, reported) in rows {
            // Arrange
            let plain = request(From::ResponsesIngress, tools, choice);
            let want = if reported {
                vec!["forced_tool_choice"]
            } else {
                vec![]
            };

            // Act
            let sent = send(lane, &with_setting(&plain, &json!(true)));

            // Assert
            assert_eq!(sent.withheld, want, "{lane:?}, {shape}: {}", sent.body);
            let unstated = send(lane, &plain).withheld;
            assert_eq!(unstated, want, "{lane:?}, {shape}: without the setting");
        }
    }
}

/// A provider built without the router holds the operator's extras in its
/// own config, which the request does not show.
#[test]
fn a_chat_provider_config_value_stands_over_the_client_choice() {
    use crate::openai_compat::{HistoryReasoning, ReasoningDialect};
    // Arrange
    let req = request(From::ResponsesIngress, vec![function_tool("lookup")], None);
    let config = json!({"parallel_tool_calls": true});

    // Act
    let body = crate::openai_compat::request::normalize(
        "p",
        &with_setting(&req, &json!(true)),
        ReasoningDialect::OpenAi,
        HistoryReasoning::Auto,
        Some(&config),
    )
    .expect("normalizes");

    // Assert
    assert_eq!(body["parallel_tool_calls"], true, "{body}");
}

/// An operator's `payload_extras` ship as written on every provider, so a
/// value of the operator's own is no lost client choice.
#[test]
fn an_operator_value_that_ships_is_neither_lost_nor_declared_removed() {
    for (lane, sent_at) in [
        (
            Lane::Converse,
            "/additionalModelRequestFields/parallel_tool_calls",
        ),
        (Lane::Gemini, "/parallel_tool_calls"),
    ] {
        // Arrange
        let req = request(From::OpenaiIngress, vec![function_tool("lookup")], None);

        // Act
        let sent = send(lane, &with_operator_value(req, false));

        // Assert
        assert_eq!(
            sent.body.pointer(sent_at),
            Some(&json!(false)),
            "{}",
            sent.body
        );
        assert_eq!((sent.lost, sent.edits), (0, vec![]), "{lane:?}");
    }
}

// ---------------------------------------------------------------------------
// Chat: the read the router repairs on
// ---------------------------------------------------------------------------

/// Every request shape above, from every client, saying one call, several,
/// nothing, or a value that is no choice.
fn chat_requests() -> Vec<(String, ChatRequest)> {
    let mut rows = Vec::new();
    let mut shapes = carried_rows();
    shapes.push((
        "hosted tool alone",
        request(From::ResponsesIngress, vec![hosted_tool()], None),
        false,
    ));
    shapes.push((
        "tools forbidden by an object",
        request(
            From::ResponsesIngress,
            vec![function_tool("lookup")],
            Some(json!({"type": "none"})),
        ),
        false,
    ));
    for (shape, plain, _) in shapes {
        for from in CLIENTS {
            let mut plain = plain.clone();
            plain.routectl_internal.provenance = from;
            if from == From::AnthropicIngress
                && plain.tool_choice.as_ref().is_some_and(Value::is_string)
            {
                continue;
            }
            if from == From::AnthropicIngress && shape == "named forced" {
                plain.tool_choice = Some(json!({"type": "tool", "name": "lookup"}));
            }
            for one_call in [json!(true), json!(false), json!("junk")] {
                rows.push((
                    format!("{from:?}, {shape}, one call {one_call}"),
                    with_setting(&plain, &one_call),
                ));
            }
            rows.push((format!("{from:?}, {shape}, unstated"), plain));
        }
    }
    rows
}

#[test]
fn the_choice_reads_as_carried_exactly_when_the_chat_body_holds_the_field() {
    let mut carried = 0;
    let rows = chat_requests();
    for (name, req) in &rows {
        // Act
        let body = send(Lane::Chat, req).body;

        // Assert
        let in_body = body.get("parallel_tool_calls").is_some();
        assert_eq!(
            super::chat_carries_parallel_choice(req),
            in_body,
            "{name}: {body}"
        );
        carried += usize::from(in_body);
    }
    assert!(0 < carried && carried < rows.len(), "both answers occur");
}

#[test]
fn taking_the_choice_leaves_the_body_of_the_same_request_without_it() {
    for (name, req) in chat_requests() {
        // Arrange
        let mut want = send(Lane::Chat, &req).body;
        want.as_object_mut()
            .expect("an object")
            .remove("parallel_tool_calls");

        // Act
        let mut taken = req.clone();
        super::take_parallel_choice(&mut taken);

        // Assert
        assert_eq!(send(Lane::Chat, &taken).body, want, "{name}");
        assert!(!super::chat_carries_parallel_choice(&taken), "{name}");
    }
}

#[test]
fn an_operator_value_on_the_request_reads_as_carried() {
    for from in CLIENTS {
        for (name, client, operator) in [
            ("client silent", None, false),
            ("client agrees", Some(json!(true)), false),
            ("client overridden", Some(json!(true)), true),
        ] {
            // Arrange
            let plain = request(from, vec![function_tool("lookup")], None);
            let client = client.map_or(plain.clone(), |one| with_setting(&plain, &one));

            // Act
            let req = with_operator_value(client, operator);

            // Assert
            let body = send(Lane::Chat, &req).body;
            assert_eq!(body["parallel_tool_calls"], operator, "{from:?}, {name}");
            assert!(
                super::chat_carries_parallel_choice(&req),
                "{from:?}, {name}"
            );
        }
    }
}

/// An operator's value of any other kind goes out as written on both formats,
/// whatever the client asked for in either form, and reads as carried but as no
/// choice of the client's. A `null` is a value like any other.
///
/// Mutation check: read the operator's value as a boolean in `operator_value`
/// -> red.
#[test]
fn an_operators_non_boolean_value_goes_out_as_written_and_is_no_client_choice() {
    let kinds = [
        json!("no"),
        json!(0),
        json!(null),
        json!([]),
        json!({"a": 1}),
    ];
    for lane in [
        Lane::Chat,
        Lane::ChatMantle,
        Lane::Responses,
        Lane::ResponsesChatgptOauth,
        Lane::ResponsesMantle,
    ] {
        for from in CLIENTS {
            let plain = request(from, vec![function_tool("lookup")], None);
            for client in [plain.clone(), with_setting(&plain, &json!(true))] {
                for value in &kinds {
                    // Act
                    let req = with_operator_value(client.clone(), value.clone());
                    let sent = send(lane, &req);

                    // Assert
                    let name = format!("{lane:?}, {from:?}, {value}");
                    assert_eq!(sent.body.get("parallel_tool_calls"), Some(value), "{name}");
                    assert_eq!(parallel_calls_allowed(&req), None, "{name}");
                    assert!(super::chat_carries_parallel_choice(&req), "{name}");
                    assert_eq!(sent.edits, [], "{name}: the egress edits nothing");
                }
            }
        }
    }
}

/// An operator's object that lost a member still stands: what is left goes out,
/// and no client choice replaces it.
#[test]
fn what_is_left_of_an_operators_object_still_stands() {
    let plain = request(From::AnthropicIngress, vec![function_tool("lookup")], None);
    let asked = with_setting(&plain, &json!(true));
    let mut req = with_operator_value(asked, json!({"a": 1, "b": 2}));
    req.provider_extras = Some(json!({"parallel_tool_calls": {"b": 2}}));

    assert_eq!(parallel_calls_allowed(&req), None);
    assert_eq!(
        send(Lane::Chat, &req).body["parallel_tool_calls"],
        json!({"b": 2})
    );
}

/// Once the operator's value is taken back, the client's own is read again.
#[test]
fn an_undone_operator_value_leaves_the_clients_own() {
    let plain = request(From::OpenaiIngress, vec![function_tool("lookup")], None);
    for (operator, client, one_call) in [
        (json!("no"), json!(false), true),
        (json!({"a": 1}), json!(false), true),
        (json!({"a": 1}), json!({"b": 2}), false),
    ] {
        // Arrange
        let mut req = with_operator_value(plain.clone(), operator);
        req.provider_extras = Some(json!({ "parallel_tool_calls": client }));

        // Act / Assert
        assert!(super::chat_carries_parallel_choice(&req), "{client}");
        assert_eq!(super::chat_states_one_call(&req), one_call, "{client}");
        assert_eq!(send(Lane::Chat, &req).body["parallel_tool_calls"], client);
    }
}

// ---------------------------------------------------------------------------
// Which bodies state one call
// ---------------------------------------------------------------------------

/// [`crate::egress_states_one_call`] agrees with the body each egress builds:
/// `false` under the key beside a tool the model may call.
#[test]
fn the_one_call_answer_is_what_each_body_states_beside_a_callable_tool() {
    use routectl_core::wire_check::EgressKind;
    let lanes = [
        (Lane::Chat, EgressKind::OpenaiCompat),
        (Lane::ChatMantle, EgressKind::OpenaiCompatMantle),
        (Lane::Responses, EgressKind::OpenaiResponses),
        (Lane::ResponsesChatgptOauth, EgressKind::OpenaiResponses),
        (Lane::ResponsesMantle, EgressKind::OpenaiResponsesMantle),
    ];
    let inline = json!({"type": "additional_tools", "tools": [{"type": "web_search"}]});
    for (lane, egress) in lanes {
        let mut stated = 0;
        for from in CLIENTS {
            let mut declared_in_input = request(from, vec![], None);
            if from == From::ResponsesIngress {
                declared_in_input
                    .routectl_internal
                    .responses_input_passthrough = vec![routectl_core::ResponsesPassthroughItem {
                    modeled_prefix: 1,
                    item: inline.clone(),
                }];
            }
            let forbids = if from == From::AnthropicIngress {
                json!({"type": "none"})
            } else {
                json!("none")
            };
            let shapes = [
                ("a tool", request(from, vec![function_tool("f")], None)),
                ("no tools", request(from, vec![], None)),
                (
                    "forbidden",
                    request(from, vec![function_tool("f")], Some(forbids)),
                ),
                (
                    "a freeform tool",
                    request(from, vec![freeform_tool()], None),
                ),
                ("a hosted tool", request(from, vec![hosted_tool()], None)),
                ("a tool declared in the input", declared_in_input),
            ];
            for (shape, plain) in shapes {
                for one_call in [true, false] {
                    // Arrange
                    let req = with_setting(&plain, &json!(one_call));

                    // Act
                    let body = lane.body(&req);
                    let answer = crate::egress_states_one_call(egress, &req);

                    // Assert
                    let filled = |list: Option<&Value>| {
                        list.and_then(Value::as_array)
                            .is_some_and(|l| !l.is_empty())
                    };
                    let inline = body["input"]
                        .as_array()
                        .is_some_and(|items| items.iter().any(|item| filled(item.get("tools"))));
                    let callable =
                        (filled(body.get("tools")) || inline) && body["tool_choice"] != "none";
                    let want = body["parallel_tool_calls"] == json!(false) && callable;
                    assert_eq!(answer, want, "{lane:?} {from:?} {shape} {one_call}: {body}");
                    stated += usize::from(answer);
                }
            }
        }
        assert!(stated > 0, "premise: {lane:?} states one call somewhere");
    }
}
