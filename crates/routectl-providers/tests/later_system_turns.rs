//! System and developer turns after the conversation starts, on the
//! Anthropic-shaped egresses (anthropic-api, its Bedrock Mantle lane, and
//! Bedrock Invoke), each driven through its own provider.
//!
//! The leading run of system turns is the system prompt and is lifted into
//! the wire `system` when no top-level system ships. A later turn is an
//! instruction at its position. Where the wire accepts a `role: "system"`
//! turn there (an `assistant` turn follows, or nothing does), it rides in
//! place. Before a `user` turn, a position the wire rejects, a request that
//! did not arrive on the Anthropic ingress has the turn's content carried
//! into the adjacent user message, or, when that message cannot hold the
//! whole turn (a field the lane sends), lifted into `system` after the
//! leading run. Wherever a later turn rides in place or is carried, the
//! wire `system` stays the same bytes whatever later turns the request
//! carries, so the cached prefix holds.

#![cfg(feature = "bedrock")]

use routectl_core::{
    ChatRequest, ContentPart, KnownContentPart, Message, MessageContent, Provider,
    RequestProvenance, Role, SystemContent,
};
use routectl_providers::anthropic_api::{
    AnthropicApiConfig, AnthropicApiProvider, AuthKind, CloakConfig, MantleAuth,
};
use routectl_providers::bedrock::{
    BedrockApiShape, BedrockConfig, BedrockCreds, BedrockProvider, auth::ResolvedCreds,
};
use serde_json::{Value, json};

const LEADING_PROMPT: &str = "you are a coding agent";
const LEADING_PERMISSIONS: &str = "sandbox: workspace-write";
const MODEL_SWITCH: &str = "<model_switch>the user switched to a new model</model_switch>";

fn message(role: Role, text: &str) -> Message {
    Message {
        refusal: None,
        role,
        content: MessageContent::Text(text.into()),
        reasoning: None,
        reasoning_details: vec![],
        name: None,
        tool_call_id: None,
        tool_calls: None,
        extras: serde_json::Map::new(),
    }
}

fn tool_call_turn() -> Message {
    Message {
        tool_calls: Some(vec![json!({
            "id": "call_1",
            "type": "function",
            "function": {"name": "shell", "arguments": "{\"cmd\":\"ls\"}"},
        })]),
        content: MessageContent::Null,
        ..message(Role::Assistant, "")
    }
}

fn tool_result_turn() -> Message {
    Message {
        tool_call_id: Some("call_1".into()),
        ..message(Role::Tool, "src")
    }
}

/// The conversation after the leading run: a user turn, a tool exchange and
/// a reply, then `later` (when given) before the next user turn.
fn conversation(later: Option<&str>) -> Vec<Message> {
    let mut messages = vec![
        message(Role::User, "list the files"),
        message(Role::User, "and be quick"),
        tool_call_turn(),
        tool_result_turn(),
        message(Role::Assistant, "done"),
    ];
    if let Some(text) = later {
        messages.push(message(Role::System, text));
    }
    messages.push(message(Role::User, "now summarize"));
    messages
}

fn request(system: Option<SystemContent>, messages: Vec<Message>) -> ChatRequest {
    let mut req = ChatRequest {
        model: "claude-opus-4-8".into(),
        system,
        messages: messages.into(),
        max_tokens: Some(2048),
        ..Default::default()
    };
    req.routectl_internal.provenance = routectl_core::RequestProvenance::ResponsesIngress;
    req
}

/// A model switch mid-session from a client that sends no top-level system:
/// two leading developer turns, then the later notice before a user turn.
fn model_switch_without_system(later: Option<&str>) -> ChatRequest {
    let mut messages = vec![
        message(Role::System, LEADING_PROMPT),
        message(Role::System, LEADING_PERMISSIONS),
    ];
    messages.extend(conversation(later));
    request(None, messages)
}

/// The same switch once the ingress has hoisted the leading run into the
/// top-level system: only the later notice is left in the messages.
fn model_switch_with_system(later: Option<&str>) -> ChatRequest {
    let system = SystemContent::Text(format!("{LEADING_PROMPT}\n{LEADING_PERMISSIONS}"));
    request(Some(system), conversation(later))
}

/// The wire messages after the leading run, with the later notice carried
/// into the next user message's text.
fn carried_wire_messages() -> Value {
    json!([
        {"role": "user", "content": "list the files"},
        {"role": "user", "content": "and be quick"},
        {"role": "assistant", "content": [
            {"type": "tool_use", "id": "call_1", "name": "shell", "input": {"cmd": "ls"}},
        ]},
        {"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "call_1", "content": "src"},
        ]},
        {"role": "assistant", "content": "done"},
        {"role": "user", "content": [
            {"type": "text", "text": MODEL_SWITCH},
            {"type": "text", "text": "now summarize"},
        ]},
    ])
}

/// Builds the model-switch request with the later notice, if any.
type Builder = fn(Option<&str>) -> ChatRequest;

struct Lane {
    name: &'static str,
    normalize: fn(&ChatRequest) -> Value,
}

fn anthropic_api_config(mantle: Option<MantleAuth>) -> AnthropicApiConfig {
    AnthropicApiConfig {
        id: "later-system-turns".into(),
        auth: std::sync::Arc::new(routectl_core::StaticToken::new("test-key")),
        base_url: "https://api.anthropic.com".into(),
        anthropic_version: "2023-06-01".into(),
        auth_kind: AuthKind::ApiKey,
        header_extras: Vec::new(),
        user_agent: None,
        forward_client_headers: Vec::new(),
        context_management: false,
        session_id: None,
        cloak: CloakConfig::default(),
        use_forwarded_bearer: false,
        client_identity: false,
        mantle,
    }
}

fn on_anthropic_api(req: &ChatRequest) -> Value {
    AnthropicApiProvider::new(anthropic_api_config(None))
        .normalize_request(req)
        .expect("anthropic-api normalize")
}

fn on_mantle(req: &ChatRequest) -> Value {
    let mantle = MantleAuth {
        region: "us-west-2".into(),
        creds: ResolvedCreds::Bearer {
            key: "test-key".into(),
        },
    };
    AnthropicApiProvider::new(anthropic_api_config(Some(mantle)))
        .normalize_request(req)
        .expect("mantle normalize")
}

fn on_invoke(req: &ChatRequest) -> Value {
    let cfg = BedrockConfig {
        id: "later-system-turns-invoke".into(),
        region: "us-east-1".into(),
        model_id: "anthropic.claude-opus-4-8".into(),
        api_shape: BedrockApiShape::Invoke,
        creds: BedrockCreds::BearerKey {
            key: "test-key".into(),
        },
        user_agent: None,
        header_extras: Vec::new(),
    };
    let resolved = ResolvedCreds::Bearer {
        key: "test-key".into(),
    };
    BedrockProvider::new(cfg, resolved)
        .expect("canonical region")
        .normalize_request(req)
        .expect("invoke normalize")
}

const LANES: [Lane; 3] = [
    Lane {
        name: "anthropic-api",
        normalize: on_anthropic_api,
    },
    Lane {
        name: "bedrock-mantle",
        normalize: on_mantle,
    },
    Lane {
        name: "bedrock-invoke",
        normalize: on_invoke,
    },
];

fn system_bytes(body: &Value) -> String {
    serde_json::to_string(&body["system"]).expect("system serializes")
}

/// With no top-level system the two leading turns become the wire `system`,
/// and the later notice, which sits before a user turn, rides at the start
/// of that user message rather than in `system`.
#[test]
fn the_model_switch_shape_lifts_only_the_leading_run_on_every_lane() {
    for lane in LANES {
        // Arrange
        let req = model_switch_without_system(Some(MODEL_SWITCH));

        // Act
        let body = (lane.normalize)(&req);

        // Assert
        assert_eq!(
            body["system"],
            json!(format!("{LEADING_PROMPT}\n{LEADING_PERMISSIONS}")),
            "{}: {body}",
            lane.name
        );
        assert_eq!(body["messages"], carried_wire_messages(), "{}", lane.name);
    }
}

/// With the leading run already in the top-level system, the later notice
/// lands the same way, and the top-level system is shipped as sent.
#[test]
fn the_model_switch_shape_beside_a_top_level_system_carries_the_later_turn() {
    for lane in LANES {
        // Arrange
        let req = model_switch_with_system(Some(MODEL_SWITCH));

        // Act
        let body = (lane.normalize)(&req);

        // Assert
        assert_eq!(
            body["system"],
            json!(format!("{LEADING_PROMPT}\n{LEADING_PERMISSIONS}")),
            "{}: {body}",
            lane.name
        );
        assert_eq!(body["messages"], carried_wire_messages(), "{}", lane.name);
    }
}

/// A later turn where the wire accepts one (before an assistant turn, or at
/// the end) rides in place as a `role: "system"` message, with or without a
/// top-level system.
#[test]
fn a_later_system_turn_in_a_legal_position_rides_in_place_on_every_lane() {
    let rows: [(&str, Vec<Role>, Value); 2] = [
        (
            "before an assistant turn",
            vec![Role::User, Role::System, Role::Assistant],
            json!([
                {"role": "user", "content": "u"},
                {"role": "system", "content": "note"},
                {"role": "assistant", "content": "a"},
            ]),
        ),
        (
            "ending the array",
            vec![Role::User, Role::System],
            json!([
                {"role": "user", "content": "u"},
                {"role": "system", "content": "note"},
            ]),
        ),
    ];
    for lane in LANES {
        for (name, roles, expected) in &rows {
            for system in [None, Some(SystemContent::Text(LEADING_PROMPT.into()))] {
                // Arrange
                let messages: Vec<Message> = roles
                    .iter()
                    .map(|role| {
                        let text = match role {
                            Role::User => "u",
                            Role::Assistant => "a",
                            _ => "note",
                        };
                        message(role.clone(), text)
                    })
                    .collect();
                let has_system = system.is_some();
                let req = request(system, messages);

                // Act
                let body = (lane.normalize)(&req);

                // Assert
                assert_eq!(
                    &body["messages"], expected,
                    "{} / {name} / top-level system {has_system}",
                    lane.name
                );
                if !has_system {
                    assert!(body.get("system").is_none(), "{}: {body}", lane.name);
                }
            }
        }
    }
}

/// The wire `system` is the same bytes whether the later notice is absent,
/// present, or carries different text: a later turn never moves the cached
/// prefix. Rows for both policy paths.
#[test]
fn a_later_system_turn_leaves_the_wire_system_byte_identical_on_every_lane() {
    let builders: [(&str, Builder); 2] = [
        ("no top-level system", model_switch_without_system),
        ("top-level system", model_switch_with_system),
    ];
    for lane in LANES {
        for (name, build) in builders {
            // Arrange
            let absent = build(None);
            let present = build(Some(MODEL_SWITCH));
            let changed = build(Some("<model_switch>another model</model_switch>"));

            // Act
            let bytes: Vec<String> = [absent, present, changed]
                .iter()
                .map(|req| system_bytes(&(lane.normalize)(req)))
                .collect();

            // Assert
            assert_eq!(bytes[0], bytes[1], "{} / {name}: added turn", lane.name);
            assert_eq!(bytes[0], bytes[2], "{} / {name}: changed turn", lane.name);
        }
    }
}

/// A request from the Anthropic ingress keeps its turns where the client put
/// them, the illegal position included: the client speaks this wire and
/// sent that shape itself. Claude Code's shape (top-level system plus a
/// mid-conversation system turn) ships byte-unchanged.
#[test]
fn an_anthropic_ingress_request_keeps_its_system_turns_as_sent_on_every_lane() {
    for lane in LANES {
        // Arrange
        let mut req = request(
            Some(SystemContent::Text(LEADING_PROMPT.into())),
            vec![
                message(Role::User, "first"),
                message(Role::System, "a reminder"),
                message(Role::User, "second"),
            ],
        );
        req.routectl_internal.provenance = routectl_core::RequestProvenance::AnthropicIngress;

        // Act
        let body = (lane.normalize)(&req);

        // Assert
        assert_eq!(body["system"], json!(LEADING_PROMPT), "{}", lane.name);
        assert_eq!(
            body["messages"],
            json!([
                {"role": "user", "content": "first"},
                {"role": "system", "content": "a reminder"},
                {"role": "user", "content": "second"},
            ]),
            "{}",
            lane.name
        );
    }
}

/// A later turn after a user turn and before another is appended to the
/// preceding user message rather than prepended to the next one.
#[test]
fn a_later_system_turn_after_a_user_turn_is_appended_to_it_on_every_lane() {
    for lane in LANES {
        // Arrange
        let req = request(
            None,
            vec![
                message(Role::User, "first"),
                message(Role::System, "a reminder"),
                message(Role::User, "second"),
            ],
        );

        // Act
        let body = (lane.normalize)(&req);

        // Assert
        assert!(body.get("system").is_none(), "{}: {body}", lane.name);
        assert_eq!(
            body["messages"],
            json!([
                {"role": "user", "content": [
                    {"type": "text", "text": "first"},
                    {"type": "text", "text": "a reminder"},
                ]},
                {"role": "user", "content": "second"},
            ]),
            "{}",
            lane.name
        );
    }
}

const IMAGE_URL: &str = "https://example.com/screen.png";

/// The later notice as a client sent it, before the wire decides where it
/// goes.
#[derive(Clone, Copy, Debug)]
enum LaterTurn {
    /// Text with the `id` member every Codex message item carries.
    WithMember,
    /// Text and an image.
    WithImage,
}

impl LaterTurn {
    fn message(self, text: &str) -> Message {
        match self {
            Self::WithMember => {
                let mut extras = serde_json::Map::new();
                extras.insert("id".into(), json!("m5"));
                Message {
                    extras,
                    ..message(Role::System, text)
                }
            }
            Self::WithImage => Message {
                content: MessageContent::Parts(vec![
                    ContentPart::Known(KnownContentPart::Text {
                        text: text.into(),
                        citations: None,
                        cache_control: None,
                        extras: serde_json::Map::new(),
                    }),
                    ContentPart::Known(KnownContentPart::Image {
                        source: json!({"type": "url", "url": IMAGE_URL}),
                        cache_control: None,
                        extras: serde_json::Map::new(),
                    }),
                ]),
                ..message(Role::System, text)
            },
        }
    }

    /// The turn's blocks as they ride a user message.
    fn blocks(self, text: &str) -> Vec<Value> {
        let text = json!({"type": "text", "text": text});
        match self {
            Self::WithMember => vec![text],
            Self::WithImage => vec![
                text,
                json!({"type": "image", "source": {"type": "url", "url": IMAGE_URL}}),
            ],
        }
    }
}

/// The model-switch request with no top-level system, its later notice
/// shaped as `turn`, from a client of `provenance`.
fn model_switch_carrying(
    turn: LaterTurn,
    later: Option<&str>,
    provenance: RequestProvenance,
) -> ChatRequest {
    let mut req = model_switch_without_system(None);
    if let Some(text) = later {
        let mut messages = req.messages.to_vec();
        let next_user = messages.len() - 1;
        messages.insert(next_user, turn.message(text));
        req.messages = messages.into();
    }
    req.routectl_internal.provenance = provenance;
    req
}

/// [`carried_wire_messages`] with the notice's blocks opening the last user
/// message.
fn wire_messages_carrying(blocks: Vec<Value>) -> Value {
    let mut wire = carried_wire_messages();
    let mut content = blocks;
    content.push(json!({"type": "text", "text": "now summarize"}));
    wire[5]["content"] = Value::Array(content);
    wire
}

/// A later notice before a user turn never ships as a `role: "system"`
/// message, whatever it carries: a member the lane does not emit decides
/// nothing, and an image rides the user message, where it is legal. Both
/// are carried into the next user message, and the wire `system` holds
/// only the leading run.
#[test]
fn a_later_turn_with_a_withheld_member_or_an_image_is_carried_into_the_next_user_message() {
    let rows = [
        (
            "member a Responses client sent",
            LaterTurn::WithMember,
            RequestProvenance::ResponsesIngress,
        ),
        (
            "image from a Responses client",
            LaterTurn::WithImage,
            RequestProvenance::ResponsesIngress,
        ),
        (
            "image from a library caller",
            LaterTurn::WithImage,
            RequestProvenance::Library,
        ),
    ];
    for lane in LANES {
        for (name, turn, provenance) in rows {
            // Arrange
            let req = model_switch_carrying(turn, Some(MODEL_SWITCH), provenance);

            // Act
            let body = (lane.normalize)(&req);

            // Assert
            assert_eq!(
                body["system"],
                json!(format!("{LEADING_PROMPT}\n{LEADING_PERMISSIONS}")),
                "{} / {name}: {body}",
                lane.name
            );
            assert_eq!(
                body["messages"],
                wire_messages_carrying(turn.blocks(MODEL_SWITCH)),
                "{} / {name}",
                lane.name
            );
        }
    }
}

/// A later notice whose member the lane emits cannot join a user message
/// without losing that member, and cannot stand before the user turn: its
/// text is lifted into `system` after the leading run, as a lane with no
/// in-message system role lifts it.
#[test]
fn a_later_turn_with_an_emitted_member_before_a_user_turn_is_lifted_into_system() {
    for lane in LANES {
        // Arrange
        let req = model_switch_carrying(
            LaterTurn::WithMember,
            Some(MODEL_SWITCH),
            RequestProvenance::Library,
        );

        // Act
        let body = (lane.normalize)(&req);

        // Assert
        assert_eq!(
            body["system"],
            json!(format!(
                "{LEADING_PROMPT}\n{LEADING_PERMISSIONS}\n{MODEL_SWITCH}"
            )),
            "{}: {body}",
            lane.name
        );
        let mut expected = carried_wire_messages();
        expected[5]["content"] = json!("now summarize");
        assert_eq!(body["messages"], expected, "{}", lane.name);
        assert!(
            !body.to_string().contains("\"m5\""),
            "{}: {body}",
            lane.name
        );
    }
}

/// Before an assistant turn the wire accepts a system turn, so a later turn
/// rides in place whatever it carries, its member included where the lane
/// emits members.
#[test]
fn a_later_turn_with_a_member_or_an_image_before_an_assistant_turn_rides_in_place() {
    let text = json!({"type": "text", "text": "note"});
    let image = json!({"type": "image", "source": {"type": "url", "url": IMAGE_URL}});
    let rows = [
        (
            "withheld member",
            LaterTurn::WithMember,
            RequestProvenance::ResponsesIngress,
            json!({"role": "system", "content": "note"}),
        ),
        (
            "emitted member",
            LaterTurn::WithMember,
            RequestProvenance::Library,
            json!({"role": "system", "content": "note", "id": "m5"}),
        ),
        (
            "image",
            LaterTurn::WithImage,
            RequestProvenance::ResponsesIngress,
            json!({"role": "system", "content": [text, image]}),
        ),
    ];
    for lane in LANES {
        for (name, turn, provenance, in_place) in &rows {
            // Arrange
            let mut req = request(
                None,
                vec![
                    message(Role::User, "u"),
                    turn.message("note"),
                    message(Role::Assistant, "a"),
                ],
            );
            req.routectl_internal.provenance = *provenance;

            // Act
            let body = (lane.normalize)(&req);

            // Assert
            assert!(
                body.get("system").is_none(),
                "{} / {name}: {body}",
                lane.name
            );
            assert_eq!(
                body["messages"],
                json!([
                    {"role": "user", "content": "u"},
                    in_place,
                    {"role": "assistant", "content": "a"},
                ]),
                "{} / {name}",
                lane.name
            );
        }
    }
}

/// Where a later notice with a member or an image is carried, the wire
/// `system` is the same bytes whether it is absent, added or changed. The
/// row whose member forces the lift is exempt: a lifted turn's text is in
/// `system` by construction.
#[test]
fn a_carried_later_turn_with_a_member_or_an_image_leaves_the_wire_system_byte_identical() {
    let rows = [
        (
            "withheld member",
            LaterTurn::WithMember,
            RequestProvenance::ResponsesIngress,
        ),
        (
            "image",
            LaterTurn::WithImage,
            RequestProvenance::ResponsesIngress,
        ),
    ];
    for lane in LANES {
        for (name, turn, provenance) in rows {
            // Arrange
            let requests = [
                model_switch_carrying(turn, None, provenance),
                model_switch_carrying(turn, Some(MODEL_SWITCH), provenance),
                model_switch_carrying(
                    turn,
                    Some("<model_switch>another</model_switch>"),
                    provenance,
                ),
            ];

            // Act
            let bytes: Vec<String> = requests
                .iter()
                .map(|req| system_bytes(&(lane.normalize)(req)))
                .collect();

            // Assert
            assert_eq!(bytes[0], bytes[1], "{} / {name}: added turn", lane.name);
            assert_eq!(bytes[0], bytes[2], "{} / {name}: changed turn", lane.name);
        }
    }
}

const KEPT_LEADING: &str = "the sandbox is read-only";

/// The wire messages [`conversation`] (with no later notice) becomes.
fn plain_wire_messages() -> Value {
    let mut wire = carried_wire_messages();
    wire[5]["content"] = json!("now summarize");
    wire
}

/// A request beside a top-level system whose leading turn, shaped as `turn`,
/// the ingress could not hoist into that system and left in the messages,
/// followed by `rest`, from a client of `provenance`.
fn kept_leading_turn(
    turn: LaterTurn,
    rest: Vec<Message>,
    provenance: RequestProvenance,
) -> ChatRequest {
    let mut messages = vec![turn.message(KEPT_LEADING)];
    messages.extend(rest);
    let mut req = request(Some(SystemContent::Text(LEADING_PROMPT.into())), messages);
    req.routectl_internal.provenance = provenance;
    req
}

/// A leading turn kept beside a top-level system is placed by its position
/// like a later one: before the first user turn it never ships as a
/// `role: "system"` message, its blocks open that user message, and the
/// wire `system` is the top-level system alone.
#[test]
fn a_kept_leading_turn_before_a_user_turn_is_carried_into_it_on_every_lane() {
    let rows = [
        (
            "member a Responses client sent",
            LaterTurn::WithMember,
            RequestProvenance::ResponsesIngress,
        ),
        (
            "image from a Responses client",
            LaterTurn::WithImage,
            RequestProvenance::ResponsesIngress,
        ),
        (
            "image from a Chat client",
            LaterTurn::WithImage,
            RequestProvenance::OpenaiIngress,
        ),
        (
            "image from a library caller",
            LaterTurn::WithImage,
            RequestProvenance::Library,
        ),
    ];
    for lane in LANES {
        for (name, turn, provenance) in rows {
            // Arrange
            let req = kept_leading_turn(turn, conversation(None), provenance);

            // Act
            let body = (lane.normalize)(&req);

            // Assert
            assert_eq!(
                system_bytes(&body),
                system_bytes(&json!({"system": LEADING_PROMPT})),
                "{} / {name}: {body}",
                lane.name
            );
            let mut expected = plain_wire_messages();
            let mut opening = turn.blocks(KEPT_LEADING);
            opening.push(json!({"type": "text", "text": "list the files"}));
            expected[0]["content"] = Value::Array(opening);
            assert_eq!(body["messages"], expected, "{} / {name}", lane.name);
        }
    }
}

/// A kept leading turn whose member the lane emits cannot join the user
/// message without losing that member, and cannot stand before it: its text
/// is lifted into `system` after the top-level system.
#[test]
fn a_kept_leading_turn_with_an_emitted_member_before_a_user_turn_is_lifted_into_system() {
    for lane in LANES {
        // Arrange
        let req = kept_leading_turn(
            LaterTurn::WithMember,
            conversation(None),
            RequestProvenance::Library,
        );

        // Act
        let body = (lane.normalize)(&req);

        // Assert
        assert_eq!(
            body["system"],
            json!([
                {"type": "text", "text": LEADING_PROMPT},
                {"type": "text", "text": KEPT_LEADING},
            ]),
            "{}: {body}",
            lane.name
        );
        assert_eq!(body["messages"], plain_wire_messages(), "{}", lane.name);
        assert!(
            !body.to_string().contains("\"m5\""),
            "{}: {body}",
            lane.name
        );
    }
}

/// Where the wire accepts a system turn (an `assistant` turn follows, or
/// nothing does), a kept leading turn rides in place whatever it carries.
#[test]
fn a_kept_leading_turn_in_a_legal_position_rides_in_place_on_every_lane() {
    let text = json!({"type": "text", "text": KEPT_LEADING});
    let image = json!({"type": "image", "source": {"type": "url", "url": IMAGE_URL}});
    let rows = [
        (
            "withheld member before an assistant turn",
            LaterTurn::WithMember,
            RequestProvenance::ResponsesIngress,
            true,
            json!({"role": "system", "content": KEPT_LEADING}),
        ),
        (
            "emitted member before an assistant turn",
            LaterTurn::WithMember,
            RequestProvenance::Library,
            true,
            json!({"role": "system", "content": KEPT_LEADING, "id": "m5"}),
        ),
        (
            "image ending the array",
            LaterTurn::WithImage,
            RequestProvenance::ResponsesIngress,
            false,
            json!({"role": "system", "content": [text, image]}),
        ),
    ];
    for lane in LANES {
        for (name, turn, provenance, assistant_follows, in_place) in &rows {
            // Arrange
            let rest = if *assistant_follows {
                vec![message(Role::Assistant, "a")]
            } else {
                Vec::new()
            };
            let req = kept_leading_turn(*turn, rest, *provenance);

            // Act
            let body = (lane.normalize)(&req);

            // Assert
            assert_eq!(
                body["system"],
                json!(LEADING_PROMPT),
                "{} / {name}",
                lane.name
            );
            let mut expected = vec![in_place.clone()];
            if *assistant_follows {
                expected.push(json!({"role": "assistant", "content": "a"}));
            }
            assert_eq!(
                body["messages"],
                Value::Array(expected),
                "{} / {name}",
                lane.name
            );
        }
    }
}

/// A request from the Anthropic ingress keeps a leading turn beside its
/// top-level system where the client put it, before the user turn included.
#[test]
fn an_anthropic_ingress_request_keeps_its_leading_turn_as_sent_on_every_lane() {
    for lane in LANES {
        // Arrange
        let req = kept_leading_turn(
            LaterTurn::WithImage,
            vec![message(Role::User, "u")],
            RequestProvenance::AnthropicIngress,
        );

        // Act
        let body = (lane.normalize)(&req);

        // Assert
        assert_eq!(body["system"], json!(LEADING_PROMPT), "{}", lane.name);
        assert_eq!(
            body["messages"],
            json!([
                {"role": "system", "content": LaterTurn::WithImage.blocks(KEPT_LEADING)},
                {"role": "user", "content": "u"},
            ]),
            "{}",
            lane.name
        );
    }
}
