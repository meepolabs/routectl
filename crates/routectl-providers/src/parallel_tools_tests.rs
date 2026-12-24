//! What each egress does with a one-call-at-a-time request at the edges: no
//! tools on the wire, a choice that forbids or forces a tool, no choice, and
//! a choice the egress itself drops. Bodies are compared with the same
//! request without the setting.

use std::sync::Arc;

use routectl_core::wire_check::{EditKind, EditSite, LaneClass, Leg, WireTap, diff};
use routectl_core::{
    ChatRequest, CustomTool, Message, MessageContent, Provider, RequestProvenance as From, Role,
    ToolDef,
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

fn with_operator_value(mut req: ChatRequest, parallel: bool) -> ChatRequest {
    let layer = json!({"parallel_tool_calls": parallel});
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

#[derive(Clone, Copy, Debug)]
enum Lane {
    Anthropic,
    Invoke,
    Chat,
    Responses,
    ResponsesChatgptOauth,
    ResponsesMantle,
    Converse,
    Gemini,
}

impl Lane {
    const fn token(self) -> &'static str {
        match self {
            Self::Anthropic => "anthropic",
            Self::Invoke => "bedrock-invoke",
            Self::Chat => "openai-compat",
            Self::Responses | Self::ResponsesChatgptOauth | Self::ResponsesMantle => {
                "openai-responses"
            }
            Self::Converse => "bedrock-converse",
            Self::Gemini => "gemini",
        }
    }

    fn body(self, req: &ChatRequest) -> Value {
        use crate::openai_compat::{HistoryReasoning, ReasoningDialect};
        match self {
            Self::Anthropic => {
                crate::anthropic_api::request::normalize("p", req, false, None, false, true, false)
            }
            Self::Chat => crate::openai_compat::request::normalize(
                "p",
                req,
                ReasoningDialect::OpenAi,
                HistoryReasoning::Auto,
                None,
            ),
            Self::Responses | Self::ResponsesChatgptOauth | Self::ResponsesMantle => {
                let mut cfg = crate::openai_responses::OpenAiResponsesConfig::new("p", "k");
                cfg.auth_kind = match self {
                    Self::ResponsesChatgptOauth => AuthKind::ChatgptOauth,
                    Self::ResponsesMantle => AuthKind::BedrockMantle,
                    _ => AuthKind::ApiKey,
                };
                crate::openai_responses::request::translate(&cfg, req)
                    .map(|body| serde_json::to_value(body).expect("serializes"))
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

/// What one translation did: the body, the count per class of interest, and
/// the declared edits of the setting.
struct Sent {
    body: Value,
    lost: u64,
    foreign: u64,
    edits: Vec<(EditSite, String, EditKind)>,
    findings: Vec<String>,
}

fn send(lane: Lane, req: &ChatRequest) -> Sent {
    let mut req = req.clone();
    let tap = WireTap::admitted();
    req.routectl_internal.wire_tap = Some(tap.clone());
    let before = (lane.drops(LOST), lane.drops("foreign_dialect_extra"));
    let body = lane.body(&req);
    let after = (lane.drops(LOST), lane.drops("foreign_dialect_extra"));
    let declared = tap.take_request().edits(Leg::Request).to_vec();
    let extras = req.provider_extras.clone().unwrap_or(json!({}));
    Sent {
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

const TOOL_MEMBERS: [&str; 3] = ["tools", "tool_choice", "parallel_tool_calls"];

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
