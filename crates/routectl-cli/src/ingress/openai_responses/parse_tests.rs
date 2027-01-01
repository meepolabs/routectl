//! Behavior tests for the OpenAI Responses ingress request parser.
//!
//! Mirrors the egress request_tests density: each Responses input-item
//! kind and top-level field has a behavior-named AAA test, plus the
//! three statefulness branches and the graceful-degradation path.

use super::*;
use axum::http::HeaderMap;
use axum::http::header::HeaderName;
use routectl_core::{
    ContentPart, Error, KnownContentPart, MessageContent, OPENAI_RESPONSES_V1, ReasoningDetailKind,
    Role, SystemContent, ToolDef, is_responses_family,
};
use serde_json::json;

// ---------------------------------------------------------------------------
// helpers
// ---------------------------------------------------------------------------

fn parse(body: serde_json::Value) -> ChatRequest {
    ResponsesIngress
        .parse_request_value(&HeaderMap::new(), body)
        .expect("request should parse")
}

fn parse_with_headers(headers: &HeaderMap, body: serde_json::Value) -> ChatRequest {
    ResponsesIngress
        .parse_request_value(headers, body)
        .expect("request should parse")
}

fn parse_err(body: serde_json::Value) -> Error {
    ResponsesIngress
        .parse_request_value(&HeaderMap::new(), body)
        .expect_err("request should be rejected")
}

fn alias_headers(value: &str) -> HeaderMap {
    let mut h = HeaderMap::new();
    h.insert(
        HeaderName::from_static(crate::ingress::ALIAS_HEADER),
        value.parse().unwrap(),
    );
    h
}

// ---------------------------------------------------------------------------
// model + alias header
// ---------------------------------------------------------------------------

#[test]
fn maps_model_field_to_canonical_model() {
    // Arrange
    let body = json!({ "model": "gpt-5-codex", "input": "hi" });

    // Act
    let req = parse(body);

    // Assert
    assert_eq!(req.model, "gpt-5-codex");
}

#[test]
fn alias_header_overrides_wire_model() {
    // Arrange
    let headers = alias_headers("fast");
    let body = json!({ "model": "gpt-5-codex", "input": "hi" });

    // Act
    let req = parse_with_headers(&headers, body);

    // Assert
    assert_eq!(req.model, "fast");
}

#[test]
fn stamps_responses_provenance() {
    // Arrange
    let body = json!({ "model": "m", "input": "hi" });

    // Act
    let req = parse(body);

    // Assert
    assert_eq!(
        req.routectl_internal.provenance,
        routectl_core::RequestProvenance::ResponsesIngress
    );
}

// ---------------------------------------------------------------------------
// instructions -> system
// ---------------------------------------------------------------------------

#[test]
fn lifts_instructions_into_system() {
    // Arrange
    let body = json!({ "model": "m", "instructions": "be terse", "input": "hi" });

    // Act
    let req = parse(body);

    // Assert
    match req.system {
        Some(SystemContent::Text(s)) => assert_eq!(s, "be terse"),
        other => panic!("expected SystemContent::Text, got {other:?}"),
    }
}

#[test]
fn empty_instructions_yields_no_system() {
    // Arrange: the egress always serializes instructions, even as "".
    let body = json!({ "model": "m", "instructions": "", "input": "hi" });

    // Act
    let req = parse(body);

    // Assert
    assert!(
        req.system.is_none(),
        "empty instructions must not set system"
    );
}

// ---------------------------------------------------------------------------
// input: bare string
// ---------------------------------------------------------------------------

#[test]
fn bare_string_input_becomes_single_user_message() {
    // Arrange
    let body = json!({ "model": "m", "input": "what is 2+2?" });

    // Act
    let req = parse(body);

    // Assert
    assert_eq!(req.messages.len(), 1);
    assert!(matches!(req.messages[0].role, Role::User));
    assert!(matches!(&req.messages[0].content, MessageContent::Text(t) if t == "what is 2+2?"));
}

// ---------------------------------------------------------------------------
// input: message items
// ---------------------------------------------------------------------------

#[test]
fn user_message_item_with_input_text_part() {
    // Arrange
    let body = json!({
        "model": "m",
        "input": [
            {"type": "message", "role": "user",
             "content": [{"type": "input_text", "text": "hello"}]}
        ]
    });

    // Act
    let req = parse(body);

    // Assert: single text part collapses to a flat Text content.
    assert_eq!(req.messages.len(), 1);
    assert!(matches!(req.messages[0].role, Role::User));
    assert!(matches!(&req.messages[0].content, MessageContent::Text(t) if t == "hello"));
}

#[test]
fn assistant_message_item_with_output_text_part() {
    // Arrange
    let body = json!({
        "model": "m",
        "input": [
            {"type": "message", "role": "assistant",
             "content": [{"type": "output_text", "text": "the answer"}]}
        ]
    });

    // Act
    let req = parse(body);

    // Assert
    assert!(matches!(req.messages[0].role, Role::Assistant));
    assert!(matches!(&req.messages[0].content, MessageContent::Text(t) if t == "the answer"));
}

#[test]
fn message_item_with_bare_string_content() {
    // Arrange
    let body = json!({
        "model": "m",
        "input": [{"type": "message", "role": "user", "content": "plain"}]
    });

    // Act
    let req = parse(body);

    // Assert
    assert!(matches!(&req.messages[0].content, MessageContent::Text(t) if t == "plain"));
}

#[test]
fn message_item_with_multiple_text_parts_stays_parts() {
    // Arrange: two text parts must not collapse (only a lone part does).
    let body = json!({
        "model": "m",
        "input": [
            {"type": "message", "role": "user", "content": [
                {"type": "input_text", "text": "first"},
                {"type": "input_text", "text": "second"}
            ]}
        ]
    });

    // Act
    let req = parse(body);

    // Assert
    match &req.messages[0].content {
        MessageContent::Parts(parts) => assert_eq!(parts.len(), 2),
        other => panic!("expected Parts, got {other:?}"),
    }
}

#[test]
fn message_item_with_input_image_part_preserved() {
    // Arrange
    let body = json!({
        "model": "m",
        "input": [
            {"type": "message", "role": "user", "content": [
                {"type": "input_image", "image_url": "https://example.com/x.png", "detail": "high"}
            ]}
        ]
    });

    // Act
    let req = parse(body);

    // Assert: image survives as a canonical OpenAI-shape ImageUrl part.
    match &req.messages[0].content {
        MessageContent::Parts(parts) => {
            assert_eq!(parts.len(), 1);
            match &parts[0] {
                ContentPart::Known(KnownContentPart::ImageUrl { image_url, .. }) => {
                    assert_eq!(image_url["url"], "https://example.com/x.png");
                    assert_eq!(image_url["detail"], "high");
                }
                other => panic!("expected ImageUrl part, got {other:?}"),
            }
        }
        other => panic!("expected Parts, got {other:?}"),
    }
}

#[test]
fn message_item_with_unknown_part_kind_preserved_as_other() {
    // Arrange: an unknown content block type must survive as Other, not
    // be dropped.
    let body = json!({
        "model": "m",
        "input": [
            {"type": "message", "role": "user", "content": [
                {"type": "input_audio", "audio": {"data": "AAAA"}}
            ]}
        ]
    });

    // Act
    let req = parse(body);

    // Assert
    match &req.messages[0].content {
        MessageContent::Parts(parts) => match &parts[0] {
            ContentPart::Other {
                type_tag, extras, ..
            } => {
                assert_eq!(type_tag, "input_audio");
                assert_eq!(extras["audio"]["data"], "AAAA");
            }
            other => panic!("expected Other part, got {other:?}"),
        },
        other => panic!("expected Parts, got {other:?}"),
    }
}

#[test]
fn message_item_without_type_but_with_role_is_treated_as_message() {
    // Arrange: the Responses API tolerates a `{role, content}` object
    // with no explicit type tag as an implicit message item.
    let body = json!({
        "model": "m",
        "input": [{"role": "user", "content": "implicit"}]
    });

    // Act
    let req = parse(body);

    // Assert
    assert_eq!(req.messages.len(), 1);
    assert!(matches!(&req.messages[0].content, MessageContent::Text(t) if t == "implicit"));
}

#[test]
fn unknown_role_parses_to_other_and_missing_role_to_user() {
    // Arrange
    let rows: [(&str, Option<&str>, Role); 4] = [
        ("unknown tag", Some("critic"), Role::Other("critic".into())),
        ("missing role", None, Role::User),
        ("developer", Some("developer"), Role::System),
        ("assistant", Some("assistant"), Role::Assistant),
    ];

    for (name, wire, expected) in rows {
        // Act
        let role = super::parse::parse_role(wire);

        // Assert
        assert_eq!(
            role.as_wire_str(),
            expected.as_wire_str(),
            "row `{name}`: {role:?}"
        );
        assert_eq!(
            matches!(role, Role::Other(_)),
            matches!(expected, Role::Other(_)),
            "row `{name}`: {role:?}"
        );
    }
}

#[test]
fn system_role_message_item_maps_to_role_system() {
    // Arrange
    let body = json!({
        "model": "m",
        "input": [{"type": "message", "role": "system", "content": "sys"}]
    });

    // Act
    let req = parse(body);

    // Assert: in-array system items are lifted into req.system (matching
    // lift_system_messages semantics), not left as loose Role::System
    // messages in the messages array.
    match req.system {
        Some(SystemContent::Text(s)) => assert_eq!(s, "sys"),
        other => panic!("expected SystemContent::Text, got {other:?}"),
    }
    assert!(
        req.messages.is_empty(),
        "system message must be removed from messages array"
    );
}

#[test]
fn developer_role_message_item_maps_to_role_system() {
    // Arrange: the Responses `developer` role is a privileged-instruction
    // role; canonical has no distinct developer role, so it folds into
    // System (same target as `system`). Pin it so a later edit can't
    // silently demote it to user.
    let body = json!({
        "model": "m",
        "input": [{"type": "message", "role": "developer", "content": "dev"}]
    });

    // Act
    let req = parse(body);

    // Assert: developer role items are lifted into req.system, not left
    // as loose Role::System messages in the messages array.
    match req.system {
        Some(SystemContent::Text(s)) => assert_eq!(s, "dev"),
        other => panic!("expected SystemContent::Text, got {other:?}"),
    }
    assert!(
        req.messages.is_empty(),
        "developer message must be removed from messages array"
    );
}

/// A system or developer item carrying a non-text block is not lifted:
/// `instructions` holds text only, so the whole item stays a message in
/// place with every block, for each egress to forward or count.
#[test]
fn a_system_item_with_a_non_text_block_stays_in_place_with_every_part() {
    let image = json!({"type": "input_image", "image_url": "https://example.com/a.png"});
    let unknown = json!({"type": "future_block", "payload": {"k": 1}});
    let rows = [
        ("system, image block", "system", image.clone()),
        ("system, unknown block", "system", unknown.clone()),
        ("developer, image block", "developer", image),
        ("developer, unknown block", "developer", unknown),
    ];
    for (name, role, block) in rows {
        let body = json!({"model": "m", "input": [
            {"type": "message", "role": "user", "content": "hi"},
            {"type": "message", "role": role,
             "content": [{"type": "input_text", "text": "look"}, block]}]});

        let req = parse(body);

        assert!(req.system.is_none(), "{name}: nothing lifted");
        assert_eq!(req.messages.len(), 2, "{name}");
        let kept = &req.messages[1];
        assert!(matches!(kept.role, Role::System), "{name}");
        let MessageContent::Parts(parts) = &kept.content else {
            panic!("{name}: expected parts, got {:?}", kept.content);
        };
        assert_eq!(parts.len(), 2, "{name}: every block kept");
        assert!(
            matches!(&parts[0], ContentPart::Known(KnownContentPart::Text { text, .. }) if text == "look"),
            "{name}"
        );
        assert!(
            !matches!(&parts[1], ContentPart::Known(KnownContentPart::Text { .. })),
            "{name}: the non-text block survives"
        );
    }
}

/// One row: its name, the client body, and the lift edits expected.
type LiftEditRow = (
    &'static str,
    Value,
    Vec<(&'static str, routectl_core::wire_check::EditKind)>,
);

/// The lift declares the edits it makes to a Responses body, at `input[]`
/// indices: each lifted leading item is removed and its text lands in
/// `instructions`, added when the client sent none and rewritten when it
/// did. A later system or developer item and a kept developer item stay in
/// place with the role they came in with, so they declare nothing.
#[test]
fn the_responses_lift_declares_its_edits_at_input_indices() {
    use EditKind::{Add, Remove, Rewrite};
    use routectl_core::wire_check::{EditKind, EditSite};

    let msg = |role: &str, text: &str| json!({"type": "message", "role": role, "content": text});
    let image_dev = json!({"type": "message", "role": "developer",
                           "content": [{"type": "input_image", "image_url": "https://e/a.png"}]});
    let call = json!({"type": "function_call", "call_id": "c1", "name": "f", "arguments": "{}"});
    let rows: Vec<LiftEditRow> = vec![
        (
            "leading system, no instructions",
            json!({"model": "m", "input": [msg("system", "a"), msg("user", "hi")]}),
            vec![("/instructions", Add), ("/input/0", Remove)],
        ),
        (
            "leading developer after instructions",
            json!({"model": "m", "instructions": "be brief",
                   "input": [msg("developer", "d"), msg("user", "hi")]}),
            vec![("/instructions", Rewrite), ("/input/0", Remove)],
        ),
        (
            "two leading developer items",
            json!({"model": "m", "input": [
                msg("developer", "a"), msg("developer", "b"), msg("user", "hi")]}),
            vec![
                ("/instructions", Add),
                ("/input/0", Remove),
                ("/input/1", Remove),
            ],
        ),
        (
            "later developer after instructions stays in place",
            json!({"model": "m", "instructions": "be brief",
                   "input": [msg("user", "hi"), msg("developer", "d")]}),
            vec![],
        ),
        (
            "later system after an attached function_call item stays in place",
            json!({"model": "m", "input": [
                msg("assistant", "x"), call, msg("system", "s"), msg("user", "hi")]}),
            vec![],
        ),
        (
            "kept developer item",
            json!({"model": "m", "input": [msg("user", "hi"), image_dev]}),
            vec![],
        ),
        (
            "no system",
            json!({"model": "m", "input": [msg("user", "hi")]}),
            vec![],
        ),
    ];
    for (name, body, want) in rows {
        let req = parse(body);

        let got: Vec<(String, EditKind)> = req
            .routectl_internal
            .declared_edits
            .iter()
            .filter(|e| e.site() == EditSite::SystemMessageLift)
            .map(|e| (e.path().to_string(), e.kind()))
            .collect();
        let want: Vec<(String, EditKind)> =
            want.into_iter().map(|(p, k)| (p.to_string(), k)).collect();
        assert_eq!(got, want, "{name}");
    }
}

fn text_item(role: &str, kind: &str, text: &str) -> Value {
    json!({"type": "message", "role": role, "content": [{"type": kind, "text": text}]})
}

/// The input Codex sends on a model switch: no `instructions`, two leading
/// developer items, a tool round, and a later developer notice before the
/// next user turn.
fn model_switch_input(notice: &str) -> Value {
    json!([
        text_item("developer", "input_text", "permissions"),
        text_item("developer", "input_text", "environment"),
        text_item("user", "input_text", "context"),
        text_item("user", "input_text", "fix the test"),
        {"type": "function_call", "call_id": "c1", "name": "shell", "arguments": "{}"},
        {"type": "function_call_output", "call_id": "c1", "output": "ok"},
        text_item("assistant", "output_text", "done"),
        text_item("developer", "input_text", notice),
        text_item("user", "input_text", "continue"),
    ])
}

/// Only the leading developer items become the system prompt; the later
/// developer notice stays a system turn at its position, recorded as a
/// developer turn so a Responses egress sends it back with its role, and
/// the lift declares only the leading items it removed.
#[test]
fn the_model_switch_shape_lifts_only_the_leading_developer_items() {
    use routectl_core::wire_check::{EditKind, EditSite};

    // Arrange
    let body = json!({"model": "m", "input": model_switch_input("switched model")});

    // Act
    let req = parse(body);

    // Assert
    assert_eq!(
        serde_json::to_value(&req.system).expect("serializes"),
        json!("permissions\nenvironment")
    );
    let roles: Vec<&str> = req.messages.iter().map(|m| m.role.as_wire_str()).collect();
    assert_eq!(
        roles,
        [
            "user",
            "user",
            "assistant",
            "tool",
            "assistant",
            "system",
            "user"
        ]
    );
    let later = serde_json::to_value(&req.messages[5].content).expect("serializes");
    assert_eq!(later.to_string(), json!("switched model").to_string());
    assert_eq!(req.routectl_internal.responses_developer_turns, vec![5]);
    let lift: Vec<(String, EditKind)> = req
        .routectl_internal
        .declared_edits
        .iter()
        .filter(|e| e.site() == EditSite::SystemMessageLift)
        .map(|e| (e.path().to_string(), e.kind()))
        .collect();
    assert_eq!(
        lift,
        vec![
            ("/instructions".to_string(), EditKind::Add),
            ("/input/0".to_string(), EditKind::Remove),
            ("/input/1".to_string(), EditKind::Remove),
        ]
    );
}

/// Two requests that differ only in a later developer item carry
/// byte-identical system prompts.
#[test]
fn a_later_developer_item_leaves_the_system_prompt_bytes_unchanged() {
    let system_bytes = |notice: &str| {
        let req = parse(json!({"model": "m", "input": model_switch_input(notice)}));
        serde_json::to_vec(&req.system).expect("bytes")
    };

    let (a, b) = (
        system_bytes("switched to one"),
        system_bytes("switched to two"),
    );

    assert_eq!(a, b);
    assert_eq!(a, br#""permissions\nenvironment""#);
}

/// One row: its name, the client `input[]`, and the item normalization
/// edits expected, as (site, path, kind).
type ItemEditRow = (
    &'static str,
    Value,
    Vec<(
        routectl_core::wire_check::EditSite,
        &'static str,
        routectl_core::wire_check::EditKind,
    )>,
);

/// Each client item is declared at its own `input[]` index with the edit the
/// Responses egress makes when it rebuilds the item: an implicit message
/// gains its `type`, a string content is rebuilt as an array, and an empty
/// reasoning content is left out. Array content, an empty message content
/// (the egress drops the item whole) and a lifted item declare nothing.
#[test]
fn input_items_declare_their_normalization_at_client_indices() {
    use routectl_core::wire_check::EditKind::{Add, Remove, Rewrite};
    use routectl_core::wire_check::EditSite::{EmptyValueOmit, ResponsesItemNormalize};

    let call = json!({"type": "function_call", "call_id": "c1", "name": "f", "arguments": "{}"});
    let output = json!({"type": "function_call_output", "call_id": "c1", "output": "ok"});
    let array = json!([{"type": "input_text", "text": "hi"}]);
    let rows: Vec<ItemEditRow> = vec![
        (
            "implicit item with array content",
            json!([{"role": "user", "content": array}]),
            vec![(ResponsesItemNormalize, "/input/0/type", Add)],
        ),
        (
            "implicit item with string content",
            json!([{"role": "user", "content": "hi"}]),
            vec![
                (ResponsesItemNormalize, "/input/0/content", Rewrite),
                (ResponsesItemNormalize, "/input/0/type", Add),
            ],
        ),
        (
            "explicit item with string content",
            json!([{"type": "message", "role": "user", "content": "hi"}]),
            vec![(ResponsesItemNormalize, "/input/0/content", Rewrite)],
        ),
        (
            "explicit item with array content",
            json!([{"type": "message", "role": "user", "content": array}]),
            vec![],
        ),
        (
            "explicit item with empty array content",
            json!([{"type": "message", "role": "assistant", "content": []}]),
            vec![],
        ),
        (
            "explicit item with null content",
            json!([{"type": "message", "role": "assistant", "content": null}]),
            vec![],
        ),
        (
            "explicit item with empty string content",
            json!([{"type": "message", "role": "assistant", "content": ""}]),
            vec![],
        ),
        (
            "implicit item with empty string content",
            json!([{"role": "assistant", "content": ""}]),
            vec![],
        ),
        (
            "reasoning with empty array content",
            json!([{"type": "reasoning", "summary": [], "content": [],
                    "encrypted_content": "s"}]),
            vec![(EmptyValueOmit, "/input/0/content", Remove)],
        ),
        (
            "reasoning with null content",
            json!([{"type": "reasoning", "summary": [], "content": null,
                    "encrypted_content": "s"}]),
            vec![(EmptyValueOmit, "/input/0/content", Remove)],
        ),
        (
            "reasoning with empty string content",
            json!([{"type": "reasoning", "summary": [], "content": "",
                    "encrypted_content": "s"}]),
            vec![(EmptyValueOmit, "/input/0/content", Remove)],
        ),
        (
            "reasoning with no content member",
            json!([{"type": "reasoning", "summary": [], "encrypted_content": "s"}]),
            vec![],
        ),
        (
            "reasoning with text content",
            json!([{"type": "reasoning", "summary": [],
                    "content": [{"type": "reasoning_text", "text": "t"}]}]),
            vec![],
        ),
        (
            "indices count passthrough, call and output items",
            json!([
                {"type": "local_shell_call", "call_id": "x"},
                call,
                output,
                {"role": "user", "content": "hi"}
            ]),
            vec![
                (ResponsesItemNormalize, "/input/3/content", Rewrite),
                (ResponsesItemNormalize, "/input/3/type", Add),
            ],
        ),
        (
            "a lifted item declares nothing and later indices hold",
            json!([
                {"role": "system", "content": "be brief"},
                {"role": "user", "content": "hi"}
            ]),
            vec![
                (ResponsesItemNormalize, "/input/1/content", Rewrite),
                (ResponsesItemNormalize, "/input/1/type", Add),
            ],
        ),
        (
            "a kept developer item is declared in place",
            json!([
                {"role": "user", "content": "hi"},
                {"role": "developer",
                 "content": [{"type": "input_image", "image_url": "https://e/a.png"}]}
            ]),
            vec![
                (ResponsesItemNormalize, "/input/0/content", Rewrite),
                (ResponsesItemNormalize, "/input/0/type", Add),
                (ResponsesItemNormalize, "/input/1/type", Add),
            ],
        ),
    ];
    for (name, input, want) in rows {
        // Act
        let req = parse(json!({"model": "m", "input": input}));

        // Assert
        let got: Vec<_> = req
            .routectl_internal
            .declared_edits
            .iter()
            .filter(|e| matches!(e.site(), ResponsesItemNormalize | EmptyValueOmit))
            .map(|e| (e.site(), e.path().to_string(), e.kind()))
            .collect();
        let want: Vec<_> = want
            .into_iter()
            .map(|(site, path, kind)| (site, path.to_string(), kind))
            .collect();
        assert_eq!(got, want, "{name}");
    }
}

#[test]
fn a_string_input_declares_only_its_rewrite_into_one_user_message() {
    use routectl_core::wire_check::{DeclaredEdit, EditSite};
    let rewrite = DeclaredEdit::text_to_user_message(EditSite::ResponsesItemNormalize, "/input");

    // Act
    let req = parse(json!({"model": "m", "input": "hi"}));

    // Assert
    assert_eq!(
        req.routectl_internal.declared_edits,
        [rewrite.expect("a matchable path")]
    );
}

// ---------------------------------------------------------------------------
// function_call -> tool_calls
// ---------------------------------------------------------------------------

#[test]
fn function_call_item_attaches_to_assistant_tool_calls() {
    // Arrange: an assistant message followed by its function_call item.
    let body = json!({
        "model": "m",
        "input": [
            {"type": "message", "role": "assistant",
             "content": [{"type": "output_text", "text": "calling tool"}]},
            {"type": "function_call", "call_id": "call_1", "name": "get_weather",
             "arguments": "{\"city\":\"SF\"}"}
        ]
    });

    // Act
    let req = parse(body);

    // Assert: the call attaches to the existing assistant turn.
    assert_eq!(req.messages.len(), 1);
    let calls = req.messages[0]
        .tool_calls
        .as_ref()
        .expect("tool_calls present");
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["id"], "call_1");
    assert_eq!(calls[0]["function"]["name"], "get_weather");
    assert_eq!(calls[0]["function"]["arguments"], "{\"city\":\"SF\"}");
}

#[test]
fn function_call_item_opens_assistant_turn_when_none_trailing() {
    // Arrange: a function_call with no preceding assistant message.
    let body = json!({
        "model": "m",
        "input": [
            {"type": "message", "role": "user", "content": "hi"},
            {"type": "function_call", "call_id": "call_9", "name": "f", "arguments": "{}"}
        ]
    });

    // Act
    let req = parse(body);

    // Assert: a fresh assistant turn carries the call.
    assert_eq!(req.messages.len(), 2);
    assert!(matches!(req.messages[1].role, Role::Assistant));
    let calls = req.messages[1]
        .tool_calls
        .as_ref()
        .expect("tool_calls present");
    assert_eq!(calls[0]["id"], "call_9");
}

#[test]
fn function_call_item_falls_back_to_id_when_call_id_absent() {
    // Arrange: some clients ship `id` instead of `call_id`.
    let body = json!({
        "model": "m",
        "input": [
            {"type": "function_call", "id": "fc_42", "name": "f", "arguments": "{}"}
        ]
    });

    // Act
    let req = parse(body);

    // Assert
    let calls = req.messages[0].tool_calls.as_ref().unwrap();
    assert_eq!(calls[0]["id"], "fc_42");
}

// ---------------------------------------------------------------------------
// function_call_output -> tool result message
// ---------------------------------------------------------------------------

#[test]
fn function_call_output_item_becomes_tool_message() {
    // Arrange
    let body = json!({
        "model": "m",
        "input": [
            {"type": "function_call_output", "call_id": "call_1", "output": "72F and sunny"}
        ]
    });

    // Act
    let req = parse(body);

    // Assert
    assert_eq!(req.messages.len(), 1);
    assert!(matches!(req.messages[0].role, Role::Tool));
    assert_eq!(req.messages[0].tool_call_id.as_deref(), Some("call_1"));
    assert!(matches!(&req.messages[0].content, MessageContent::Text(t) if t == "72F and sunny"));
}

#[test]
fn function_call_output_item_with_array_output_collapses_text() {
    // Arrange: the output body may be an array of typed content items.
    let body = json!({
        "model": "m",
        "input": [
            {"type": "function_call_output", "call_id": "c1", "output": [
                {"type": "input_text", "text": "result"}
            ]}
        ]
    });

    // Act
    let req = parse(body);

    // Assert
    assert!(matches!(&req.messages[0].content, MessageContent::Text(t) if t == "result"));
}

#[test]
fn function_call_output_input_file_parks_as_other_with_its_fields() {
    // Arrange: a tool output carrying text plus a native input_file block.
    let body = json!({
        "model": "m",
        "input": [
            {"type": "function_call_output", "call_id": "c1", "output": [
                {"type": "input_text", "text": "see file"},
                {"type": "input_file", "filename": "notes.txt",
                 "file_data": "data:text/plain;base64,S0lURQ==",
                 "file_url": "https://example.com/notes.txt"}
            ]}
        ]
    });

    // Act
    let req = parse(body);

    // Assert: the block becomes the forward-compat carrier, `type` lifted
    // into the tag and every other field kept verbatim in extras.
    let MessageContent::Parts(parts) = &req.messages[0].content else {
        panic!("a mixed output stays parts: {:?}", req.messages[0].content);
    };
    assert_eq!(parts.len(), 2);
    let ContentPart::Other {
        type_tag, extras, ..
    } = &parts[1]
    else {
        panic!("input_file must park as Other: {:?}", parts[1]);
    };
    assert_eq!(type_tag, "input_file");
    assert_eq!(
        serde_json::Value::Object(extras.clone()),
        json!({
            "filename": "notes.txt",
            "file_data": "data:text/plain;base64,S0lURQ==",
            "file_url": "https://example.com/notes.txt"
        })
    );
}

// ---------------------------------------------------------------------------
// reasoning item -> reasoning_details
// ---------------------------------------------------------------------------

#[test]
fn reasoning_item_maps_summary_to_reasoning_details() {
    // Arrange
    let body = json!({
        "model": "m",
        "input": [
            {"type": "message", "role": "assistant",
             "content": [{"type": "output_text", "text": "answer"}]},
            {"type": "reasoning", "id": "rs_1",
             "summary": [{"type": "summary_text", "text": "step one"}],
             "encrypted_content": ""}
        ]
    });

    // Act
    let req = parse(body);

    // Assert: details attach to the assistant turn with the v1 format tag.
    let details = &req.messages[0].reasoning_details;
    assert_eq!(details.len(), 1);
    assert!(matches!(details[0].kind, ReasoningDetailKind::Summary));
    assert_eq!(details[0].id.as_deref(), Some("rs_1"));
    assert_eq!(details[0].format.as_deref(), Some(OPENAI_RESPONSES_V1));
    assert_eq!(details[0].payload["text"], "step one");
}

#[test]
fn reasoning_item_preserves_encrypted_content_signature() {
    // Arrange
    let body = json!({
        "model": "m",
        "input": [
            {"type": "reasoning", "id": "rs_2",
             "summary": [],
             "content": [{"type": "reasoning_text", "text": "chain"}],
             "encrypted_content": "SIG-XYZ"}
        ]
    });

    // Act
    let req = parse(body);

    // Assert: text detail + encrypted-signature detail are both present.
    let details = &req.messages[0].reasoning_details;
    assert!(
        details
            .iter()
            .any(|d| matches!(d.kind, ReasoningDetailKind::Text) && d.payload["text"] == "chain")
    );
    let enc = details
        .iter()
        .find(|d| matches!(d.kind, ReasoningDetailKind::Encrypted))
        .expect("encrypted detail present");
    assert_eq!(enc.payload["encrypted_content"], "SIG-XYZ");
}

#[test]
fn reasoning_item_with_inner_encrypted_content_block() {
    // Arrange: a reasoning_encrypted entry inside the content array.
    let body = json!({
        "model": "m",
        "input": [
            {"type": "reasoning", "id": "rs_3", "summary": [],
             "content": [{"type": "reasoning_encrypted", "encrypted_content": "INNER"}],
             "encrypted_content": ""}
        ]
    });

    // Act
    let req = parse(body);

    // Assert
    let details = &req.messages[0].reasoning_details;
    let enc = details
        .iter()
        .find(|d| matches!(d.kind, ReasoningDetailKind::Encrypted))
        .expect("encrypted detail present");
    assert_eq!(enc.payload["encrypted_content"], "INNER");
}

// ---------------------------------------------------------------------------
// tools + tool_choice
// ---------------------------------------------------------------------------

#[test]
fn flat_function_tool_becomes_custom_tooldef() {
    // Arrange: the Responses flat function shape (no nested `function`).
    let body = json!({
        "model": "m",
        "input": "hi",
        "tools": [{
            "type": "function",
            "name": "get_weather",
            "description": "current weather",
            "parameters": {"type": "object", "properties": {"city": {"type": "string"}}},
            "strict": true
        }]
    });

    // Act
    let req = parse(body);

    // Assert
    let tools = req.tools.expect("tools present");
    assert_eq!(tools.len(), 1);
    match &tools[0] {
        ToolDef::Custom(c) => {
            assert_eq!(c.name, "get_weather");
            assert_eq!(c.description.as_deref(), Some("current weather"));
            assert_eq!(c.input_schema["properties"]["city"]["type"], "string");
            assert_eq!(c.strict, Some(true));
        }
        other => panic!("expected ToolDef::Custom, got {other:?}"),
    }
}

#[test]
fn unknown_tool_shape_passes_through_as_other() {
    // Arrange: a builtin / unknown tool kind must not be coerced.
    let body = json!({
        "model": "m",
        "input": "hi",
        "tools": [{"type": "web_search_preview"}]
    });

    // Act
    let req = parse(body);

    // Assert
    let tools = req.tools.expect("tools present");
    assert!(matches!(&tools[0], ToolDef::Other(_)));
}

/// A responses-lite style body: no top-level `tools`, every declaration
/// rides an `additional_tools` input item ahead of the conversation.
fn additional_tools_body(tools: serde_json::Value) -> serde_json::Value {
    json!({
        "model": "m",
        "input": [
            {"type": "additional_tools", "id": "at_1", "role": "developer", "tools": tools},
            {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "hi"}]}
        ]
    })
}

#[test]
fn additional_tools_input_item_merges_into_canonical_tools() {
    // Arrange
    let body = additional_tools_body(json!([
        {
            "type": "function",
            "name": "shell",
            "parameters": {"type": "object", "properties": {"cmd": {"type": "string"}}}
        },
        {"type": "web_search"}
    ]));

    // Act
    let req = parse(body);

    // Assert
    let tools = req.tools.expect("additional_tools must populate req.tools");
    assert_eq!(tools.len(), 1, "only the function is canonical: {tools:?}");
    match &tools[0] {
        ToolDef::Custom(c) => {
            assert_eq!(c.name, "shell");
            assert_eq!(c.input_schema["properties"]["cmd"]["type"], "string");
        }
        other => panic!("expected Custom, got {other:?}"),
    }
}

#[test]
fn additional_tools_item_is_still_preserved_for_same_dialect_replay() {
    // Arrange
    let body = additional_tools_body(json!([{"type": "function", "name": "shell"}]));
    let item = body["input"][0].clone();

    // Act
    let req = parse(body);

    // Assert
    let passthrough = &req.routectl_internal.responses_input_passthrough;
    assert_eq!(passthrough.len(), 1);
    assert_eq!(passthrough[0].item, item);
    assert_eq!(passthrough[0].modeled_prefix, 0);
    assert_eq!(req.messages.len(), 1, "the user turn still parses");
}

#[test]
fn additional_tools_append_after_top_level_tools_in_input_order() {
    // Arrange
    let body = json!({
        "model": "m",
        "tools": [{"type": "function", "name": "top"}],
        "input": [
            {"type": "additional_tools", "role": "developer", "tools": [{"type": "function", "name": "first"}]},
            {"type": "message", "role": "user", "content": "hi"},
            {"type": "additional_tools", "role": "developer", "tools": [{"type": "function", "name": "second"}]}
        ]
    });

    // Act
    let req = parse(body);

    // Assert
    let names: Vec<&str> = req
        .tools
        .as_deref()
        .expect("tools present")
        .iter()
        .map(|t| match t {
            ToolDef::Custom(c) => c.name.as_str(),
            other => panic!("expected Custom, got {other:?}"),
        })
        .collect();
    assert_eq!(names, vec!["top", "first", "second"]);
}

fn custom_named<'a>(tools: &'a [ToolDef], name: &str) -> Vec<&'a routectl_core::CustomTool> {
    tools
        .iter()
        .filter_map(|t| match t {
            ToolDef::Custom(c) if c.name == name => Some(c),
            _ => None,
        })
        .collect()
}

#[test]
fn inline_function_redeclaring_a_top_level_function_replaces_it_in_place() {
    // Arrange: the inline declaration differs from the top-level one in
    // schema, description, and strictness.
    let body = json!({
        "model": "m",
        "tools": [
            {
                "type": "function",
                "name": "shell",
                "description": "top-level",
                "parameters": {"type": "object", "properties": {"old": {"type": "string"}}},
                "strict": false
            },
            {"type": "function", "name": "after"}
        ],
        "input": [{
            "type": "additional_tools",
            "role": "developer",
            "tools": [
                {
                    "type": "function",
                    "name": "shell",
                    "description": "inline",
                    "parameters": {"type": "object", "properties": {"new": {"type": "integer"}}},
                    "strict": true
                },
                {"type": "function", "name": "extra"}
            ]
        }]
    });

    // Act
    let req = parse(body);

    // Assert
    let tools = req.tools.expect("tools present");
    let names: Vec<&str> = tools
        .iter()
        .map(|t| match t {
            ToolDef::Custom(c) => c.name.as_str(),
            other => panic!("expected Custom, got {other:?}"),
        })
        .collect();
    assert_eq!(
        names,
        vec!["shell", "after", "extra"],
        "first position kept"
    );
    let shell = custom_named(&tools, "shell");
    assert_eq!(shell.len(), 1, "one canonical declaration: {tools:?}");
    assert_eq!(shell[0].description.as_deref(), Some("inline"));
    assert_eq!(
        shell[0].input_schema,
        json!({"type": "object", "properties": {"new": {"type": "integer"}}})
    );
    assert_eq!(shell[0].strict, Some(true));
}

#[test]
fn a_later_inline_item_redeclaring_a_function_replaces_the_earlier_inline_one() {
    // Arrange
    let body = json!({
        "model": "m",
        "input": [
            {
                "type": "additional_tools",
                "role": "developer",
                "tools": [
                    {"type": "function", "name": "shell", "description": "first", "parameters": {"type": "object", "required": ["a"]}},
                    {"type": "function", "name": "other"}
                ]
            },
            {"type": "message", "role": "user", "content": "hi"},
            {
                "type": "additional_tools",
                "role": "developer",
                "tools": [
                    {"type": "function", "name": "shell", "description": "second", "parameters": {"type": "object", "required": ["b"]}, "strict": true}
                ]
            }
        ]
    });

    // Act
    let req = parse(body);

    // Assert
    let tools = req.tools.expect("tools present");
    assert_eq!(tools.len(), 2, "{tools:?}");
    let shell = custom_named(&tools, "shell");
    assert_eq!(shell.len(), 1);
    assert_eq!(shell[0].description.as_deref(), Some("second"));
    assert_eq!(shell[0].input_schema["required"], json!(["b"]));
    assert_eq!(shell[0].strict, Some(true));
    assert!(matches!(&tools[0], ToolDef::Custom(c) if c.name == "shell"));
    assert!(matches!(&tools[1], ToolDef::Custom(c) if c.name == "other"));
}

#[test]
fn inline_hosted_declarations_do_not_duplicate_or_alter_top_level_ones() {
    // Arrange
    let body = json!({
        "model": "m",
        "tools": [{"type": "web_search"}],
        "input": [{
            "type": "additional_tools",
            "role": "developer",
            "tools": [{"type": "web_search"}, {"type": "web_search", "search_context_size": "high"}]
        }]
    });

    // Act
    let req = parse(body);

    // Assert
    let tools = req.tools.expect("top-level tools present");
    assert_eq!(tools.len(), 1, "{tools:?}");
    assert!(matches!(&tools[0], ToolDef::Other(v) if v == &json!({"type": "web_search"})));
}

#[test]
fn namespace_members_flatten_beside_function_siblings_and_the_item_replays_whole() {
    // Arrange: a namespace container between an ordinary function and a
    // hosted tool, all in one inline item.
    let body = json!({
        "model": "m",
        "input": [
            {
                "type": "additional_tools",
                "role": "developer",
                "tools": [
                    {"type": "function", "name": "shell", "parameters": {"type": "object"}},
                    {
                        "type": "namespace",
                        "name": "mcp_docs",
                        "tools": [
                            {"type": "function", "name": "nested_lookup", "parameters": {"type": "object"}}
                        ]
                    },
                    {"type": "web_search"}
                ]
            },
            {"type": "message", "role": "user", "content": "hi"}
        ]
    });
    let item = body["input"][0].clone();

    // Act
    let req = parse(body);

    // Assert
    let tools = req
        .tools
        .expect("the function sibling and the member merge");
    assert_eq!(tools.len(), 2, "{tools:?}");
    assert!(matches!(&tools[0], ToolDef::Custom(c) if c.name == "shell"));
    assert!(matches!(&tools[1], ToolDef::Custom(c) if c.name == "nested_lookup"));
    let rendered = serde_json::to_string(&tools).expect("tools render");
    assert!(!rendered.contains("namespace"), "{rendered}");
    assert!(!rendered.contains("mcp_docs"), "{rendered}");
    assert!(!rendered.contains("web_search"), "{rendered}");
    let namespaces = &req.routectl_internal.responses_namespaces;
    assert_eq!(
        namespaces.members.get("nested_lookup").map(String::as_str),
        Some("mcp_docs")
    );
    assert!(
        namespaces.containers.is_empty(),
        "the item carries its own container"
    );
    let passthrough = &req.routectl_internal.responses_input_passthrough;
    assert_eq!(passthrough.len(), 1);
    assert_eq!(
        serde_json::to_vec(&passthrough[0].item).expect("item renders"),
        serde_json::to_vec(&item).expect("item renders"),
        "the declaring item replays byte-for-byte"
    );
}

/// One inline item mixing a valid function with every declaration kind that
/// has no portable canonical form. Each opaque entry carries a distinctive
/// marker so a leak into canonical tools is visible in the rendered output.
fn mixed_inline_item() -> serde_json::Value {
    json!({
        "type": "additional_tools",
        "role": "developer",
        "tools": [
            {"type": "function", "name": "shell", "parameters": {"type": "object", "properties": {"cmd": {"type": "string"}}}},
            {"type": "file_search", "vector_store_ids": ["vs_marker_hosted"]},
            {
                "type": "mcp",
                "server_label": "marker_mcp_label",
                "server_url": "https://marker-mcp.example.invalid/sse",
                "headers": {"Authorization": "Bearer marker-mcp-credential"}
            },
            {
                "type": "namespace",
                "name": "marker_namespace",
                "tools": [{
                    "type": "mcp",
                    "server_label": "marker_nested_label",
                    "headers": {"Authorization": "Bearer marker-nested-credential"}
                }]
            },
            {"type": "marker_future_kind", "token": "marker-unknown-secret"},
            {"type": "function", "name": "marker_bad_description", "description": 42},
            {"type": "function", "description": "marker_nameless"}
        ]
    })
}

const OPAQUE_MARKERS: &[&str] = &[
    "vs_marker_hosted",
    "marker_mcp_label",
    "marker-mcp.example.invalid",
    "marker-mcp-credential",
    "marker_namespace",
    "marker_nested_label",
    "marker-nested-credential",
    "marker_future_kind",
    "marker-unknown-secret",
    "marker_bad_description",
    "marker_nameless",
];

#[test]
fn mixed_inline_item_admits_only_the_normalized_function_canonically() {
    // Arrange
    let item = mixed_inline_item();
    let body = json!({
        "model": "m",
        "input": [item.clone(), {"type": "message", "role": "user", "content": "hi"}]
    });

    // Act
    let req = parse(body);

    // Assert
    let tools = req.tools.expect("the function is canonical");
    assert_eq!(tools.len(), 1, "{tools:?}");
    match &tools[0] {
        ToolDef::Custom(c) => {
            assert_eq!(c.name, "shell");
            assert_eq!(c.input_schema["properties"]["cmd"]["type"], "string");
        }
        other => panic!("expected Custom, got {other:?}"),
    }
    let canonical = serde_json::to_string(&tools).expect("tools render");
    for marker in OPAQUE_MARKERS {
        assert!(!canonical.contains(marker), "{marker} leaked: {canonical}");
    }
}

#[test]
fn mixed_inline_item_keeps_every_opaque_marker_in_the_passthrough() {
    // Arrange
    let item = mixed_inline_item();
    let body = json!({
        "model": "m",
        "input": [item.clone(), {"type": "message", "role": "user", "content": "hi"}]
    });

    // Act
    let req = parse(body);

    // Assert
    let passthrough = &req.routectl_internal.responses_input_passthrough;
    assert_eq!(passthrough.len(), 1);
    let replayed = serde_json::to_vec(&passthrough[0].item).expect("item renders");
    assert_eq!(
        replayed,
        serde_json::to_vec(&item).expect("item renders"),
        "the declaring item replays byte-for-byte"
    );
    let replayed = String::from_utf8(replayed).expect("utf8");
    for marker in OPAQUE_MARKERS {
        assert!(replayed.contains(marker), "{marker} missing: {replayed}");
    }
}

#[test]
fn an_inline_item_holding_only_opaque_declarations_adds_no_canonical_tools() {
    // Arrange: every non-function entry of the mixed item, and nothing else.
    let mut item = mixed_inline_item();
    item["tools"].as_array_mut().expect("tools array").remove(0);
    let body = json!({"model": "m", "input": [item]});

    // Act
    let req = parse(body);

    // Assert
    assert!(req.tools.is_none(), "{:?}", req.tools);
    assert_eq!(req.routectl_internal.responses_input_passthrough.len(), 1);
}

#[test]
fn a_malformed_inline_function_does_not_replace_a_valid_top_level_one() {
    // Arrange
    let body = json!({
        "model": "m",
        "tools": [{"type": "function", "name": "shell", "description": "top-level"}],
        "input": [{
            "type": "additional_tools",
            "role": "developer",
            "tools": [{"type": "function", "name": "shell", "description": 42}]
        }]
    });

    // Act
    let req = parse(body);

    // Assert
    let tools = req.tools.expect("tools present");
    assert_eq!(tools.len(), 1, "{tools:?}");
    assert!(
        matches!(&tools[0], ToolDef::Custom(c) if c.description.as_deref() == Some("top-level")),
        "{tools:?}"
    );
}

#[test]
fn top_level_opaque_tools_stay_canonical_beside_an_inline_item() {
    // Arrange: top-level hosted and MCP declarations keep their existing
    // ToolDef::Other treatment; the inline filter applies only to inline items.
    let mcp = json!({"type": "mcp", "server_label": "top_mcp", "server_url": "https://top.example.invalid/sse"});
    let body = json!({
        "model": "m",
        "tools": [{"type": "web_search"}, mcp.clone()],
        "input": [{
            "type": "additional_tools",
            "role": "developer",
            "tools": [{"type": "function", "name": "shell"}, {"type": "file_search"}]
        }]
    });

    // Act
    let req = parse(body);

    // Assert
    let tools = req.tools.expect("tools present");
    assert_eq!(tools.len(), 3, "{tools:?}");
    assert!(matches!(&tools[0], ToolDef::Other(v) if v == &json!({"type": "web_search"})));
    assert!(matches!(&tools[1], ToolDef::Other(v) if v == &mcp));
    assert!(matches!(&tools[2], ToolDef::Custom(c) if c.name == "shell"));
}

#[test]
fn an_inline_item_holding_only_an_empty_namespace_adds_no_canonical_tools() {
    // Arrange
    let body = json!({
        "model": "m",
        "input": [{
            "type": "additional_tools",
            "role": "developer",
            "tools": [{"type": "namespace", "name": "ns", "tools": []}]
        }]
    });

    // Act
    let req = parse(body);

    // Assert
    assert!(req.tools.is_none(), "{:?}", req.tools);
    assert_eq!(req.routectl_internal.responses_input_passthrough.len(), 1);
}

#[test]
fn an_inline_item_holding_only_a_namespace_adds_its_function_members() {
    // Arrange
    let body = json!({
        "model": "m",
        "input": [{
            "type": "additional_tools",
            "role": "developer",
            "tools": [{"type": "namespace", "name": "ns", "tools": [
                {"type": "function", "name": "ns_member"}
            ]}]
        }]
    });

    // Act
    let req = parse(body);

    // Assert
    let tools = req.tools.expect("the member is canonical");
    assert_eq!(tools.len(), 1, "{tools:?}");
    assert!(matches!(&tools[0], ToolDef::Custom(c) if c.name == "ns_member"));
    assert_eq!(req.routectl_internal.responses_input_passthrough.len(), 1);
}

#[test]
fn additional_tools_item_without_a_tools_array_adds_nothing() {
    // Arrange
    let body = json!({
        "model": "m",
        "input": [
            {"type": "additional_tools", "role": "developer"},
            {"type": "additional_tools", "role": "developer", "tools": "not-an-array"},
            {"type": "additional_tools", "role": "developer", "tools": []}
        ]
    });

    // Act
    let req = parse(body);

    // Assert
    assert!(req.tools.is_none(), "{:?}", req.tools);
    assert_eq!(req.routectl_internal.responses_input_passthrough.len(), 3);
}

#[test]
fn request_without_additional_tools_keeps_tools_absent() {
    // Arrange: positive control -- an unrelated unmodeled item kind must
    // not be mistaken for a tool declaration.
    let body = json!({
        "model": "m",
        "input": [
            {"type": "local_shell_call", "call_id": "c1", "tools": [{"type": "function", "name": "x"}]},
            {"type": "message", "role": "user", "content": "hi"}
        ]
    });

    // Act
    let req = parse(body);

    // Assert
    assert!(req.tools.is_none(), "{:?}", req.tools);
}

#[test]
fn tool_choice_string_passes_through_verbatim() {
    for tc in ["auto", "required", "none"] {
        // Arrange
        let body = json!({ "model": "m", "input": "hi", "tool_choice": tc });

        // Act
        let req = parse(body);

        // Assert: ingress is shape-agnostic; egress translates per-upstream.
        assert_eq!(req.tool_choice, Some(json!(tc)));
    }
}

#[test]
fn tool_choice_flat_named_function_normalizes_to_nested() {
    // Arrange -- the Responses wire forces a named tool with the flat
    // {type:function, name:X} shape.
    let body = json!({
        "model": "m",
        "input": "hi",
        "tool_choice": {"type": "function", "name": "get_weather"},
    });

    // Act
    let req = parse(body);

    // Assert -- ingress normalizes to the nested OpenAI form both egress
    // mappers already consume.
    assert_eq!(
        req.tool_choice,
        Some(json!({"type": "function", "function": {"name": "get_weather"}}))
    );
}

#[test]
fn tool_choice_nested_named_function_passes_through_verbatim() {
    // Arrange -- an already-nested named forcing choice.
    let tc = json!({"type": "function", "function": {"name": "get_weather"}});
    let body = json!({ "model": "m", "input": "hi", "tool_choice": tc });

    // Act
    let req = parse(body);

    // Assert -- normalization is a no-op on the canonical shape.
    assert_eq!(req.tool_choice, Some(tc));
}

// ---------------------------------------------------------------------------
// reasoning effort + max_output_tokens + text.format
// ---------------------------------------------------------------------------

#[test]
fn reasoning_object_maps_effort_to_reasoning_config() {
    // Arrange
    let body = json!({
        "model": "m",
        "input": "hi",
        "reasoning": {"effort": "high", "summary": "auto"}
    });

    // Act
    let req = parse(body);

    // Assert
    assert_eq!(req.reasoning.unwrap().effort.as_deref(), Some("high"));
}

#[test]
fn reasoning_summary_only_carries_to_provider_extras() {
    // Arrange: a summary-only reasoning object carries no effort, so the
    // canonical ReasoningConfig stays None -- but the summary must survive
    // under provider_extras["reasoning"] for the Responses egress to re-emit
    // (the historical drop was the confirmed bug).
    let body = json!({
        "model": "m",
        "input": "hi",
        "reasoning": {"summary": "auto"}
    });

    // Act
    let req = parse(body);

    // Assert
    assert!(req.reasoning.is_none());
    assert_eq!(
        req.provider_extras.unwrap()["reasoning"],
        json!({"summary": "auto"})
    );
}

#[test]
fn reasoning_effort_lifts_and_summary_carries_together() {
    // Arrange: effort lifts into canonical config; the summary rides along
    // in the provider_extras remainder (effort is stripped out of it).
    let body = json!({
        "model": "m",
        "input": "hi",
        "reasoning": {"effort": "high", "summary": "concise"}
    });

    // Act
    let req = parse(body);

    // Assert
    assert_eq!(
        req.reasoning.as_ref().unwrap().effort.as_deref(),
        Some("high")
    );
    assert_eq!(
        req.provider_extras.unwrap()["reasoning"],
        json!({"summary": "concise"})
    );
}

#[test]
fn reasoning_context_and_mode_carry_to_provider_extras() {
    // Arrange: context and mode both survive the ingress under the
    // reasoning remainder.
    let body = json!({
        "model": "m",
        "input": "hi",
        "reasoning": {"effort": "medium", "context": "all_turns", "mode": "pro"}
    });

    // Act
    let req = parse(body);

    // Assert
    assert_eq!(
        req.reasoning.as_ref().unwrap().effort.as_deref(),
        Some("medium")
    );
    assert_eq!(
        req.provider_extras.unwrap()["reasoning"],
        json!({"context": "all_turns", "mode": "pro"})
    );
}

#[test]
fn reasoning_arbitrary_mode_string_passes_through_unvalidated() {
    // Arrange: mode is an intentionally open enum on the Responses schema;
    // an unrecognized value must pass through, not 400.
    let body = json!({
        "model": "m",
        "input": "hi",
        "reasoning": {"mode": "some-future-mode"}
    });

    // Act
    let req = parse(body);

    // Assert
    assert_eq!(
        req.provider_extras.unwrap()["reasoning"],
        json!({"mode": "some-future-mode"})
    );
}

#[test]
fn reasoning_non_string_mode_bool_forwards_verbatim() {
    // Arrange: mode's type is upstream's business -- a bool rides the
    // remainder untouched rather than earning a local 400.
    let body = json!({
        "model": "m",
        "input": "hi",
        "reasoning": {"mode": false}
    });

    // Act
    let req = parse(body);

    // Assert
    assert_eq!(
        req.provider_extras.unwrap()["reasoning"],
        json!({"mode": false})
    );
}

#[test]
fn reasoning_non_string_mode_number_forwards_verbatim() {
    // Arrange: a numeric mode likewise forwards; routectl polices no
    // reasoning sub-key vocabulary.
    let body = json!({
        "model": "m",
        "input": "hi",
        "reasoning": {"mode": 123}
    });

    // Act
    let req = parse(body);

    // Assert
    assert_eq!(
        req.provider_extras.unwrap()["reasoning"],
        json!({"mode": 123})
    );
}

#[test]
fn reasoning_null_summary_is_treated_as_unset() {
    // Arrange: a null summary means "unset" -- it must not carry to the
    // egress (where it would block the "auto" default) nor 400.
    let body = json!({
        "model": "m",
        "input": "hi",
        "reasoning": {"effort": "high", "summary": null, "context": "all_turns"}
    });

    // Act
    let req = parse(body);

    // Assert: effort lifts; only the non-null context remains.
    assert_eq!(
        req.reasoning.as_ref().unwrap().effort.as_deref(),
        Some("high")
    );
    assert_eq!(
        req.provider_extras.unwrap()["reasoning"],
        json!({"context": "all_turns"})
    );
}

#[test]
fn reasoning_unknown_summary_value_forwards_verbatim() {
    // Arrange: summary is not a routectl-owned enum -- an unrecognized value
    // rides the remainder instead of drawing a local 400.
    let body = json!({
        "model": "m",
        "input": "hi",
        "reasoning": {"summary": "verbose"}
    });

    // Act
    let req = parse(body);

    // Assert
    assert_eq!(
        req.provider_extras.unwrap()["reasoning"],
        json!({"summary": "verbose"})
    );
}

#[test]
fn reasoning_unknown_context_value_forwards_verbatim() {
    // Arrange: same for context -- upstream owns which values it accepts.
    let body = json!({
        "model": "m",
        "input": "hi",
        "reasoning": {"context": "everything"}
    });

    // Act
    let req = parse(body);

    // Assert
    assert_eq!(
        req.provider_extras.unwrap()["reasoning"],
        json!({"context": "everything"})
    );
}

#[test]
fn max_output_tokens_maps_to_max_tokens() {
    // Arrange
    let body = json!({ "model": "m", "input": "hi", "max_output_tokens": 4096 });

    // Act
    let req = parse(body);

    // Assert
    assert_eq!(req.max_tokens, Some(4096));
}

#[test]
fn text_format_maps_to_response_format() {
    // Arrange: the FLAT json_schema shape a native Responses client
    // sends. Canonical is the nested OpenAI Chat-Completions shape every
    // egress reads, so the lift must rewrite, not copy.
    let body = json!({
        "model": "m",
        "input": "hi",
        "text": {"format": {
            "type": "json_schema",
            "name": "out",
            "schema": {"type": "object"},
            "strict": true
        }}
    });

    // Act
    let req = parse(body);

    // Assert: every non-`type` key moved wholesale into the member.
    assert_eq!(
        req.response_format,
        Some(json!({
            "type": "json_schema",
            "json_schema": {
                "name": "out",
                "schema": {"type": "object"},
                "strict": true
            }
        }))
    );
}

#[test]
fn text_format_json_schema_sibling_key_survives_the_nesting() {
    // Arrange: a key neither routectl nor the current Responses wire
    // names. The rewrite moves every non-`type` key, so a future sibling
    // rides into the member rather than being enumerated away.
    let body = json!({
        "model": "m",
        "input": "hi",
        "text": {"format": {
            "type": "json_schema",
            "schema": {"type": "object"},
            "marker_future_sibling": "kept"
        }}
    });

    // Act
    let req = parse(body);

    // Assert
    assert_eq!(
        req.response_format.as_ref().and_then(|rf| rf
            .get("json_schema")
            .and_then(|js| js.get("marker_future_sibling"))),
        Some(&json!("kept")),
        "unknown sibling must ride into the member: {:?}",
        req.response_format
    );
}

#[test]
fn schemaless_text_format_json_schema_still_nests() {
    // Arrange: a json_schema tag with nothing to nest. Normalizing it
    // anyway keeps the rewrite total on the tag, so no egress reader
    // meets a second shape.
    let body = json!({
        "model": "m",
        "input": "hi",
        "text": {"format": {"type": "json_schema"}}
    });

    // Act
    let req = parse(body);

    // Assert
    assert_eq!(
        req.response_format,
        Some(json!({"type": "json_schema", "json_schema": {}}))
    );
}

#[test]
fn text_format_with_an_unknown_tag_passes_through_verbatim() {
    // Arrange: the rewrite fires only on `json_schema`. Every other tag
    // rides untouched, mirroring normalize_tool_choice.
    let format = json!({"type": "marker_unknown_tag", "schema": {"type": "object"}});
    let body = json!({
        "model": "m",
        "input": "hi",
        "text": {"format": format}
    });

    // Act
    let req = parse(body);

    // Assert
    assert_eq!(req.response_format, Some(format));
}

#[test]
fn non_object_text_format_passes_through_verbatim() {
    // Arrange
    let body = json!({
        "model": "m",
        "input": "hi",
        "text": {"format": "json_schema"}
    });

    // Act
    let req = parse(body);

    // Assert
    assert_eq!(req.response_format, Some(json!("json_schema")));
}

#[test]
fn an_already_nested_text_format_is_not_nested_a_second_time() {
    // A Chat-shaped `text.format` reaches this ingress too. Nesting it again
    // would bury the schema one level below where every egress reader looks,
    // turning a directive that worked on all five lanes into a drop.
    // Arrange
    let format = json!({
        "type": "json_schema",
        "json_schema": {"name": "out", "schema": {"type": "object"}}
    });
    let body = json!({"model": "m", "input": "hi", "text": {"format": format}});

    // Act
    let req = parse(body);

    // Assert: unchanged, and the schema still sits where the egresses read it.
    assert_eq!(req.response_format.as_ref(), Some(&format));
    assert!(
        req.response_format
            .as_ref()
            .and_then(|rf| rf.pointer("/json_schema/schema"))
            .is_some(),
        "the schema must stay at json_schema.schema: {:?}",
        req.response_format
    );
    assert!(
        req.response_format
            .as_ref()
            .and_then(|rf| rf.pointer("/json_schema/json_schema"))
            .is_none(),
        "double-nested: {:?}",
        req.response_format
    );
}

#[test]
fn instructions_and_in_array_system_item_both_preserved_in_system() {
    // Arrange: both the top-level `instructions` field and an in-array
    // system message carry content. The lift must merge both into
    // req.system so neither is silently dropped.
    let body = json!({
        "model": "m",
        "instructions": "from instructions",
        "input": [
            {"type": "message", "role": "system", "content": "from in-array system"},
            {"type": "message", "role": "user", "content": "hello"}
        ]
    });

    // Act
    let req = parse(body);

    // Assert: both texts survive concatenated in req.system.
    match &req.system {
        Some(SystemContent::Text(s)) => {
            assert!(
                s.contains("from instructions"),
                "instructions text missing from system: {s:?}"
            );
            assert!(
                s.contains("from in-array system"),
                "in-array system text missing from system: {s:?}"
            );
        }
        other => panic!("expected SystemContent::Text, got {other:?}"),
    }
    // The system item is removed from the messages array; only the user
    // message remains.
    assert_eq!(req.messages.len(), 1);
    assert!(matches!(req.messages[0].role, Role::User));
}

#[test]
fn instructions_and_in_array_developer_item_both_preserved_in_system() {
    // Arrange: same as above but with role "developer" (the o-series /
    // Responses privileged-instruction variant of "system").
    let body = json!({
        "model": "m",
        "instructions": "from instructions",
        "input": [
            {"type": "message", "role": "developer", "content": "from developer"},
            {"type": "message", "role": "user", "content": "hello"}
        ]
    });

    // Act
    let req = parse(body);

    // Assert
    match &req.system {
        Some(SystemContent::Text(s)) => {
            assert!(
                s.contains("from instructions"),
                "instructions missing: {s:?}"
            );
            assert!(
                s.contains("from developer"),
                "developer text missing: {s:?}"
            );
        }
        other => panic!("expected SystemContent::Text, got {other:?}"),
    }
    assert_eq!(req.messages.len(), 1);
    assert!(matches!(req.messages[0].role, Role::User));
}

#[test]
fn text_verbosity_survives_into_provider_extras() {
    // Arrange: a `text` object carrying both `format` (which is lifted
    // into response_format) and a sibling field `verbosity`. The sibling
    // must survive into provider_extras.text for forward-compat, since
    // "text" is a handled top-level field and the extras sweep never sees
    // its contents.
    let format = json!({"type": "text"});
    let body = json!({
        "model": "m",
        "input": "hi",
        "text": {
            "format": format,
            "verbosity": "detailed"
        }
    });

    // Act
    let req = parse(body);

    // Assert: format lifted into response_format.
    assert_eq!(req.response_format.as_ref(), Some(&format));

    // Assert: verbosity survives in provider_extras["text"].
    let extras = req
        .provider_extras
        .as_ref()
        .expect("provider_extras present");
    let text_extras = extras
        .get("text")
        .expect("text key present in provider_extras");
    assert_eq!(
        text_extras["verbosity"], "detailed",
        "verbosity must survive in provider_extras.text: {text_extras:?}"
    );
    // format must NOT be re-emitted in extras (it was lifted).
    assert!(
        text_extras.get("format").is_none(),
        "format must not appear in provider_extras.text: {text_extras:?}"
    );
}

// ---------------------------------------------------------------------------
// scalar passthroughs
// ---------------------------------------------------------------------------

#[test]
fn maps_stream_temperature_top_p() {
    // Arrange
    let body = json!({
        "model": "m", "input": "hi",
        "stream": true, "temperature": 0.3, "top_p": 0.9
    });

    // Act
    let req = parse(body);

    // Assert
    assert_eq!(req.stream, Some(true));
    assert_eq!(req.temperature, Some(0.3));
    assert_eq!(req.top_p, Some(0.9));
}

// ---------------------------------------------------------------------------
// provider_extras forward-compat sweep
// ---------------------------------------------------------------------------

#[test]
fn unknown_top_level_field_swept_into_provider_extras() {
    // Arrange: a long-tail Responses knob this ingress does not model.
    let body = json!({
        "model": "m",
        "input": "hi",
        "prompt_cache_key": "abc123",
        "service_tier": "flex"
    });

    // Act
    let req = parse(body);

    // Assert: nothing is silently dropped.
    let extras = req.provider_extras.expect("provider_extras present");
    assert_eq!(extras["prompt_cache_key"], "abc123");
    assert_eq!(extras["service_tier"], "flex");
    // The session lift is a COPY: the forwarded value stays in extras and
    // the key also lands on routectl_internal.
    assert_eq!(
        req.routectl_internal.inbound_session_key.as_deref(),
        Some("abc123"),
    );
}

#[test]
fn handled_fields_do_not_leak_into_provider_extras() {
    // Arrange
    let body = json!({
        "model": "m",
        "instructions": "sys",
        "input": "hi",
        "max_output_tokens": 10,
        "reasoning": {"effort": "low"}
    });

    // Act
    let req = parse(body);

    // Assert: a body with only handled fields produces no extras.
    assert!(
        req.provider_extras.is_none(),
        "no provider_extras expected, got {:?}",
        req.provider_extras
    );
}

// ---------------------------------------------------------------------------
// graceful degradation (Acceptance C3)
// ---------------------------------------------------------------------------

#[test]
fn unknown_input_item_kind_preserved_without_error() {
    // Arrange: a bogus item kind sits between two valid items.
    let body = json!({
        "model": "m",
        "input": [
            {"type": "message", "role": "user", "content": "before"},
            {"type": "totally_made_up_item", "weird": "payload"},
            {"type": "message", "role": "assistant",
             "content": [{"type": "output_text", "text": "after"}]}
        ]
    });

    // Act: must not error, must not panic.
    let req = parse(body);

    // Assert: the two known items parse as messages; the unmodeled one is
    // captured verbatim for a Responses egress to replay (not dropped).
    assert_eq!(req.messages.len(), 2);
    assert!(matches!(&req.messages[0].content, MessageContent::Text(t) if t == "before"));
    assert!(matches!(&req.messages[1].content, MessageContent::Text(t) if t == "after"));
    let passthrough = &req.routectl_internal.responses_input_passthrough;
    assert_eq!(passthrough.len(), 1, "unmodeled item must be preserved");
    assert_eq!(passthrough[0].item["type"], "totally_made_up_item");
    assert_eq!(passthrough[0].item["weird"], "payload");
    // One modeled message preceded it inbound, so its splice index is 1.
    assert_eq!(passthrough[0].modeled_prefix, 1);
}

#[test]
fn non_object_body_returns_validation_error() {
    // Arrange
    let body = json!("not an object");

    // Act
    let err = ResponsesIngress
        .parse_request_value(&HeaderMap::new(), body)
        .unwrap_err();

    // Assert
    assert!(matches!(err, Error::Validation(..)));
    assert_eq!(
        err.refusal_reason(),
        Some(routectl_core::RefusalReason::Unparseable)
    );
}

// ---------------------------------------------------------------------------
// statefulness contract (Acceptance C4)
// ---------------------------------------------------------------------------

#[test]
fn previous_response_id_present_returns_400_validation_error() {
    // Arrange
    let body = json!({
        "model": "m",
        "input": "continue",
        "previous_response_id": "resp_abc"
    });

    // Act
    let err = parse_err(body);

    // Assert: a stateless proxy must reject server-side state rather than
    // answer with the wrong context. Error::Validation maps to 400.
    assert_eq!(
        err.refusal_reason(),
        Some(routectl_core::RefusalReason::PreviousResponseId)
    );
    match err {
        Error::Validation(msg, _) => {
            assert!(
                msg.contains("previous_response_id"),
                "message should name the rejected field: {msg}"
            );
        }
        other => panic!("expected Error::Validation, got {other:?}"),
    }
}

#[test]
fn previous_response_id_null_is_accepted() {
    // Arrange: an explicit null is the "not set" shape and must not 400.
    let body = json!({
        "model": "m",
        "input": "hi",
        "previous_response_id": null
    });

    // Act / Assert: parses cleanly.
    let req = parse(body);
    assert_eq!(req.messages.len(), 1);
}

/// A stored conversation or a background response is server-side state
/// too: each is refused with the same reason and names its field.
#[test]
fn conversation_and_background_requests_are_refused_as_server_state() {
    let rows = [
        ("conversation id", "conversation", json!("conv_abc")),
        (
            "conversation object",
            "conversation",
            json!({"id": "conv_abc"}),
        ),
        ("background true", "background", json!(true)),
    ];
    for (row, field, value) in rows {
        // Arrange
        let mut body = json!({"model": "m", "input": "continue"});
        body[field] = value;

        // Act
        let err = parse_err(body);

        // Assert
        assert_eq!(
            err.refusal_reason(),
            Some(routectl_core::RefusalReason::PreviousResponseId),
            "{row}"
        );
        match err {
            Error::Validation(msg, _) => {
                assert!(msg.contains(field), "{row}: message names {field}: {msg}");
            }
            other => panic!("{row}: expected Error::Validation, got {other:?}"),
        }
    }
}

/// The "not set" shapes of the server-state members pass.
#[test]
fn null_conversation_and_false_background_are_accepted() {
    let rows = [
        ("conversation null", json!({"conversation": null})),
        ("background false", json!({"background": false})),
        (
            "both unset",
            json!({"conversation": null, "background": false}),
        ),
    ];
    for (row, members) in rows {
        // Arrange
        let mut body = json!({"model": "m", "input": "hi"});
        for (key, value) in members.as_object().expect("object") {
            body[key] = value.clone();
        }

        // Act
        let req = ResponsesIngress
            .parse_request_value(&HeaderMap::new(), body)
            .unwrap_or_else(|err| panic!("{row}: refused: {err:?}"));

        // Assert
        assert_eq!(req.messages.len(), 1, "{row}");
    }
}

// ---------------------------------------------------------------------------
// unmodeled input-item passthrough (ingress -> Responses egress round-trip)
// ---------------------------------------------------------------------------

/// Drive a canonical request through the Responses EGRESS and return the
/// serialized wire body. Same public entry the contract egress test uses
/// (`Provider::normalize_request`), so this exercises the real
/// ingress -> canonical -> egress path end to end.
fn responses_egress_body(req: &ChatRequest) -> serde_json::Value {
    use routectl_core::Provider;
    use routectl_providers::openai_responses::{OpenAiResponsesConfig, OpenAiResponsesProvider};

    let mut cfg = OpenAiResponsesConfig::new("openai-responses:test", "literal:test");
    cfg.persist_cookie_jar = false;
    let scratch = tempfile::tempdir().expect("cookie scratch");
    OpenAiResponsesProvider::new_with_cookie_path_for_tests(
        cfg,
        scratch.path().join("chatgpt.json"),
    )
    .normalize_request(req)
    .expect("responses egress normalize")
}

fn responses_egress_body_api_key(req: &ChatRequest) -> serde_json::Value {
    use routectl_core::Provider;
    use routectl_providers::openai_responses::{
        AuthKind, OpenAiResponsesConfig, OpenAiResponsesProvider,
    };

    let mut cfg = OpenAiResponsesConfig::new("openai-responses:test", "literal:test");
    cfg.auth_kind = AuthKind::ApiKey;
    cfg.persist_cookie_jar = false;
    let scratch = tempfile::tempdir().expect("cookie scratch");
    OpenAiResponsesProvider::new_with_cookie_path_for_tests(
        cfg,
        scratch.path().join("chatgpt.json"),
    )
    .normalize_request(req)
    .expect("responses egress normalize")
}

#[test]
fn unmodeled_input_item_kinds_round_trip_through_responses_egress() {
    // Arrange: a codex-shaped Responses request interleaving a modeled
    // message with the codex-native item kinds this hub does not model.
    let body = json!({
        "model": "gpt-5-codex",
        "input": [
            {"type": "message", "role": "user", "content": "run it"},
            {"type": "local_shell_call", "id": "lsc_1",
             "action": {"type": "exec", "command": ["ls", "-la"]}},
            {"type": "custom_tool_call", "call_id": "ctc_1",
             "name": "grep", "input": "needle"},
            {"type": "custom_tool_call_output", "call_id": "ctc_1",
             "output": "haystack"},
            {"type": "tool_search_call", "id": "tsc_1", "query": "docs"},
            {"type": "agent_message", "id": "am_1", "content": "internal note"}
        ]
    });

    // Act: ingress -> canonical -> egress wire body.
    let req = parse(body);
    let out = responses_egress_body(&req);

    // Assert: every unmodeled kind survives verbatim in the egress input[].
    let input = out["input"].as_array().expect("egress input array");
    let kinds: Vec<&str> = input
        .iter()
        .filter_map(|i| i.get("type").and_then(serde_json::Value::as_str))
        .collect();
    for kind in [
        "local_shell_call",
        "custom_tool_call",
        "custom_tool_call_output",
        "tool_search_call",
        "agent_message",
    ] {
        assert!(
            kinds.contains(&kind),
            "kind {kind} must round-trip through the Responses egress; got {kinds:?}"
        );
    }

    // The modeled user turn is still emitted (known kinds unaffected).
    assert!(
        kinds.contains(&"message"),
        "the modeled user message must still be emitted; got {kinds:?}"
    );

    // A preserved item's inner payload is forwarded byte-for-byte.
    let lsc = input
        .iter()
        .find(|i| i["type"] == "local_shell_call")
        .expect("local_shell_call present");
    assert_eq!(lsc["id"], "lsc_1");
    assert_eq!(lsc["action"]["command"][0], "ls");
    assert_eq!(lsc["action"]["command"][1], "-la");
}

#[test]
fn unknown_role_round_trips_to_the_responses_wire() {
    // Arrange
    let body = json!({
        "model": "gpt-5",
        "input": [
            {"type": "message", "role": "user", "content": "draft"},
            {"type": "message", "role": "critic", "content": [
                {"type": "input_text", "text": "review it"}
            ]}
        ]
    });

    // Act
    let req = parse(body);
    let out = responses_egress_body_api_key(&req);

    // Assert
    let roles: Vec<&str> = out["input"]
        .as_array()
        .expect("egress input array")
        .iter()
        .filter(|i| i["type"] == "message")
        .filter_map(|i| i.get("role").and_then(serde_json::Value::as_str))
        .collect();
    assert_eq!(roles, ["user", "critic"], "egress body: {out}");
}

#[test]
fn preserved_items_keep_relative_order_on_egress() {
    // Arrange: two unmodeled kinds in a fixed order.
    let body = json!({
        "model": "m",
        "input": [
            {"type": "custom_tool_call", "call_id": "c1", "name": "a", "input": "x"},
            {"type": "custom_tool_call_output", "call_id": "c1", "output": "y"}
        ]
    });

    // Act
    let req = parse(body);
    let out = responses_egress_body(&req);

    // Assert: the call precedes its output on the wire.
    let input = out["input"].as_array().expect("egress input array");
    let call_idx = input
        .iter()
        .position(|i| i["type"] == "custom_tool_call")
        .expect("custom_tool_call present");
    let out_idx = input
        .iter()
        .position(|i| i["type"] == "custom_tool_call_output")
        .expect("custom_tool_call_output present");
    assert!(
        call_idx < out_idx,
        "preserved items must keep inbound relative order"
    );
}

#[test]
fn max_output_tokens_survives_the_responses_round_trip() {
    // Arrange: a client capping the completion on the Responses ingress,
    // routed to a standard api-key model where the wire field is honored.
    let body = json!({
        "model": "gpt-5",
        "input": "hi",
        "max_output_tokens": 500
    });

    // Act: ingress -> canonical -> egress wire body.
    let req = parse(body);
    let out = responses_egress_body_api_key(&req);

    // Assert: the ceiling is intact at both hops.
    assert_eq!(req.max_tokens, Some(500));
    assert_eq!(
        out.get("max_output_tokens")
            .and_then(serde_json::Value::as_u64),
        Some(500),
        "the caller's ceiling must survive to the egress wire; got {out}"
    );
}

#[test]
fn max_output_tokens_dropped_on_the_codex_round_trip() {
    // Arrange: same capped request, but routed to the codex OAuth lane,
    // whose contract has no `max_output_tokens` field.
    let body = json!({
        "model": "gpt-5-codex",
        "input": "hi",
        "max_output_tokens": 500
    });

    // Act
    let req = parse(body);
    let out = responses_egress_body(&req);

    // Assert: the ceiling is parsed into canonical but excluded from the
    // codex wire body, since the backend rejects the contract drift.
    assert_eq!(req.max_tokens, Some(500));
    assert!(
        out.get("max_output_tokens").is_none(),
        "codex lane must not emit max_output_tokens; got {out}"
    );
}

#[test]
fn omitted_max_output_tokens_stays_omitted_on_the_round_trip() {
    // Arrange: no ceiling from the client, routed to a standard api-key
    // model where `max_output_tokens` IS an emittable wire field -- so a
    // synthesized baseline would actually show up here (the codex lane
    // gates the field off unconditionally, which would make this
    // non-injection assertion vacuous).
    let body = json!({"model": "gpt-5", "input": "hi"});

    // Act
    let mut req = parse(body);
    // Pin: even with a non-zero router carrier present, the egress must
    // not lift it onto the wire when the caller omitted the ceiling.
    req.routectl_internal.max_output_tokens = 8000;
    let out = responses_egress_body_api_key(&req);

    // Assert: routectl synthesizes nothing on this lane.
    assert_eq!(req.max_tokens, None);
    assert!(
        out.get("max_output_tokens").is_none(),
        "omission must stay omission on the Responses egress; got {out}"
    );
}

#[test]
fn known_kinds_produce_no_passthrough() {
    // Arrange: only modeled kinds -- nothing to preserve.
    let body = json!({
        "model": "m",
        "input": [
            {"type": "message", "role": "user", "content": "hi"},
            {"type": "function_call", "call_id": "call_1", "name": "f", "arguments": "{}"},
            {"type": "function_call_output", "call_id": "call_1", "output": "ok"}
        ]
    });

    // Act
    let req = parse(body);

    // Assert: no items diverted to passthrough.
    assert!(
        req.routectl_internal.responses_input_passthrough.is_empty(),
        "modeled kinds must not populate the passthrough carrier"
    );
}

// ---------------------------------------------------------------------------
// reasoning sub-key fidelity (ingress -> Responses egress wire)
//
// These drive each accepted summary/context value, a mode-only request, and
// a full effort+summary+context+mode request THROUGH the ingress into the
// canonical request and then out the real Responses egress, asserting the
// emitted wire `reasoning` object -- not by hand-constructing
// provider_extras. This closes the passthrough loop end to end.
// ---------------------------------------------------------------------------

/// Drive a Responses `reasoning` object through the ingress and back out the
/// Responses egress, returning the emitted wire `reasoning` object.
fn ingress_to_egress_reasoning(reasoning: serde_json::Value) -> serde_json::Value {
    let body = json!({ "model": "gpt-5-codex", "input": "hi", "reasoning": reasoning });
    let req = parse(body);
    let out = responses_egress_body(&req);
    out["reasoning"].clone()
}

#[test]
fn each_accepted_summary_value_reaches_the_wire_from_ingress() {
    for summary in ["auto", "concise", "detailed"] {
        // Act
        let wire = ingress_to_egress_reasoning(json!({"effort": "high", "summary": summary}));

        // Assert: the caller-set summary survives verbatim onto the wire.
        assert_eq!(
            wire,
            json!({"effort": "high", "summary": summary}),
            "summary {summary} must reach the wire from ingress; got: {wire}"
        );
    }
}

#[test]
fn each_accepted_context_value_reaches_the_wire_from_ingress() {
    for context in ["auto", "current_turn", "all_turns"] {
        // Act
        let wire = ingress_to_egress_reasoning(json!({"effort": "high", "context": context}));

        // Assert: context rides onto the wire alongside the defaulted summary.
        assert_eq!(
            wire,
            json!({"effort": "high", "summary": "auto", "context": context}),
            "context {context} must reach the wire from ingress; got: {wire}"
        );
    }
}

#[test]
fn mode_only_request_still_emits_reasoning_object_on_the_wire() {
    // Arrange/Act: a mode-only reasoning object (no effort/summary/context)
    // driven ingress -> egress.
    let wire = ingress_to_egress_reasoning(json!({"mode": "pro"}));

    // Assert: a reasoning object is emitted carrying the mode (summary
    // defaults to auto since the caller set none).
    assert_eq!(
        wire,
        json!({"summary": "auto", "mode": "pro"}),
        "a mode-only request must still emit a reasoning object; got: {wire}"
    );
}

#[test]
fn full_reasoning_request_round_trips_ingress_to_egress_byte_for_byte() {
    // Arrange/Act: a full reasoning request exercises every knob at once --
    // effort lifts into canonical, summary/context/mode ride the remainder,
    // and the egress must reassemble the exact wire object.
    let wire = ingress_to_egress_reasoning(json!({
        "effort": "high",
        "summary": "detailed",
        "context": "all_turns",
        "mode": "pro"
    }));

    // Assert: the emitted wire object matches the inbound shape byte-for-byte.
    assert_eq!(
        wire,
        json!({
            "effort": "high",
            "summary": "detailed",
            "context": "all_turns",
            "mode": "pro"
        }),
        "the full reasoning request must round-trip byte-for-byte; got: {wire}"
    );
}

#[test]
fn unknown_summary_value_reaches_the_wire_from_ingress() {
    // Act: a summary value routectl has never heard of.
    let wire = ingress_to_egress_reasoning(json!({"effort": "high", "summary": "verbose"}));

    // Assert: it reaches the wire verbatim -- upstream, not routectl, judges it.
    assert_eq!(
        wire,
        json!({"effort": "high", "summary": "verbose"}),
        "an unknown summary must reach the wire from ingress; got: {wire}"
    );
}

#[test]
fn unknown_context_value_reaches_the_wire_from_ingress() {
    // Act
    let wire = ingress_to_egress_reasoning(json!({"effort": "high", "context": "everything"}));

    // Assert: the unknown context rides alongside the defaulted summary.
    assert_eq!(
        wire,
        json!({"effort": "high", "summary": "auto", "context": "everything"}),
        "an unknown context must reach the wire from ingress; got: {wire}"
    );
}

#[test]
fn non_string_mode_reaches_the_wire_from_ingress() {
    // Act: a bool mode -- a type the Responses schema does not describe.
    let wire = ingress_to_egress_reasoning(json!({"effort": "high", "mode": false}));

    // Assert: the value's type is not policed; it forwards as given.
    assert_eq!(
        wire,
        json!({"effort": "high", "summary": "auto", "mode": false}),
        "a non-string mode must reach the wire from ingress; got: {wire}"
    );
}

#[test]
fn store_true_is_accepted_and_ignored() {
    // Arrange: store=true without previous_response_id is self-contained.
    let body = json!({ "model": "m", "input": "hi", "store": true });

    // Act
    let req = parse(body);

    // Assert: request parses, and store is not forwarded to extras.
    assert_eq!(req.messages.len(), 1);
    let store_leaked = req
        .provider_extras
        .as_ref()
        .and_then(|v| v.get("store"))
        .is_some();
    assert!(!store_leaked, "store must not leak into provider_extras");
}

#[test]
fn store_true_warns_once_per_latch_not_per_request() {
    // Arrange: a fresh latch, and a client that sends store=true every turn.
    let warned = std::sync::atomic::AtomicBool::new(false);
    let store_true = json!({ "store": true });
    let obj = store_true.as_object().expect("object");

    // Act
    let events = routectl_testkit::capture_events(|| {
        for _ in 0..3 {
            parse::warn_on_store_once(obj, &warned);
        }
    });

    // Assert
    let store_warns: Vec<_> = events
        .iter()
        .filter(|e| e.message.contains("store=true ignored"))
        .collect();
    assert_eq!(
        store_warns.len(),
        1,
        "store=true must warn once: {events:?}"
    );
    assert_eq!(store_warns[0].level, tracing::Level::WARN);
}

#[test]
fn store_false_does_not_trip_the_store_latch() {
    // Arrange
    let warned = std::sync::atomic::AtomicBool::new(false);
    let store_false = json!({ "store": false });
    let obj = store_false.as_object().expect("object");

    // Act
    let events = routectl_testkit::capture_events(|| parse::warn_on_store_once(obj, &warned));

    // Assert: no line, and the latch stays armed for a later store=true.
    assert!(
        events
            .iter()
            .all(|e| !e.message.contains("store=true ignored")),
        "store=false must not warn: {events:?}"
    );
    assert!(!warned.load(std::sync::atomic::Ordering::Relaxed));
}

#[test]
fn store_false_is_normal_stateless_path() {
    // Arrange
    let body = json!({ "model": "m", "input": "hi", "store": false });

    // Act
    let req = parse(body);

    // Assert
    assert_eq!(req.messages.len(), 1);
    assert!(req.provider_extras.is_none());
}

#[test]
fn store_absent_is_normal_stateless_path() {
    // Arrange
    let body = json!({ "model": "m", "input": "hi" });

    // Act
    let req = parse(body);

    // Assert
    assert_eq!(req.messages.len(), 1);
}

#[test]
fn store_true_with_previous_response_id_returns_400_not_warn() {
    // Arrange: the two flags together must still hard-400 on
    // previous_response_id (the reject runs before the store warn), never
    // a store warn + silent wrong answer.
    let body = json!({
        "model": "m",
        "input": "hi",
        "previous_response_id": "resp_x",
        "store": true
    });

    // Act
    let err = ResponsesIngress
        .parse_request_value(&HeaderMap::new(), body)
        .unwrap_err();

    // Assert
    assert!(matches!(err, Error::Validation(..)));
}

#[test]
fn reasoning_item_opens_assistant_turn_when_none_trailing() {
    // Arrange: a reasoning item with no preceding assistant message must
    // open a fresh assistant turn to carry its details (same open-turn
    // logic as function_call; pin it independently).
    let body = json!({
        "model": "m",
        "input": [
            {"type": "message", "role": "user", "content": "hi"},
            {"type": "reasoning", "id": "rs_1",
             "summary": [{"type": "summary_text", "text": "thinking"}]}
        ]
    });

    // Act
    let req = parse(body);

    // Assert: a fresh assistant turn carries the reasoning details.
    assert_eq!(req.messages.len(), 2);
    assert!(matches!(req.messages[1].role, Role::Assistant));
    assert!(!req.messages[1].reasoning_details.is_empty());
}

#[test]
fn stamped_ingress_tag_is_recognized_by_the_family_predicate() {
    // The ingress stamps inbound reasoning items with the compatibility
    // tag; every downstream reader gates on the family predicate, so the
    // stamp must land inside the family or reasoning replay breaks.
    assert!(is_responses_family(Some(OPENAI_RESPONSES_V1)));
}

// ---------------------------------------------------------------------------
// render surfaces
// ---------------------------------------------------------------------------

#[test]
fn render_response_emits_response_envelope() {
    // A default ChatResponse renders a well-formed Responses `response`
    // object (object/status/output present) rather than erroring.
    // Arrange
    let resp = ChatResponse::default();

    // Act
    let v = ResponsesIngress.render_response_value(resp).unwrap();

    // Assert
    assert_eq!(v["object"], "response");
    assert_eq!(v["status"], "completed");
    assert!(v["output"].is_array());
}

#[test]
fn render_chunk_emits_response_created_on_first_chunk() {
    // The first chunk opens the stream with a response.created event
    // rather than erroring. Full lifecycle coverage lives in
    // stream_tests.rs.
    // Arrange
    let chunk = ChatChunk::default();
    let mut state = ResponsesIngress.new_stream_state(&StreamRequestContext::default());

    // Act
    let events = ResponsesIngress
        .render_chunk(chunk, state.as_mut())
        .expect("render_chunk should succeed");

    // Assert
    assert!(!events.is_empty());
    assert_eq!(events[0].event.as_deref(), Some("response.created"));
}

// ---------------------------------------------------------------------------
// inbound session key
//
// These pin the HEADER SHAPES the curated allowlist accepts, not
// end-to-end coverage of the clients those shapes were captured from.
// ---------------------------------------------------------------------------

fn session_headers(name: &str, value: &str) -> HeaderMap {
    let mut h = HeaderMap::new();
    h.insert(
        HeaderName::from_bytes(name.as_bytes()).unwrap(),
        value.parse().unwrap(),
    );
    h
}

fn minimal_body() -> serde_json::Value {
    json!({ "model": "m", "input": "hi" })
}

#[test]
fn lifts_session_key_from_the_x_session_id_header() {
    // Arrange
    let headers = session_headers("x-session-id", "sid-x-session-id");

    // Act
    let req = parse_with_headers(&headers, minimal_body());

    // Assert
    assert_eq!(
        req.routectl_internal.inbound_session_key.as_deref(),
        Some("sid-x-session-id"),
    );
}

#[test]
fn lifts_session_key_from_the_session_id_underscore_header() {
    // Arrange
    let headers = session_headers("session_id", "sid-session-underscore");

    // Act
    let req = parse_with_headers(&headers, minimal_body());

    // Assert
    assert_eq!(
        req.routectl_internal.inbound_session_key.as_deref(),
        Some("sid-session-underscore"),
    );
}

#[test]
fn lifts_session_key_from_the_agent_session_id_header() {
    // Arrange
    let headers = session_headers("agent-session-id", "sid-agent-session-id");

    // Act
    let req = parse_with_headers(&headers, minimal_body());

    // Assert
    assert_eq!(
        req.routectl_internal.inbound_session_key.as_deref(),
        Some("sid-agent-session-id"),
    );
}

#[test]
fn lifts_session_key_from_the_x_task_id_header() {
    // Arrange
    let headers = session_headers("x-task-id", "sid-x-task-id");

    // Act
    let req = parse_with_headers(&headers, minimal_body());

    // Assert
    assert_eq!(
        req.routectl_internal.inbound_session_key.as_deref(),
        Some("sid-x-task-id"),
    );
}

#[test]
fn lifts_session_key_from_the_session_id_hyphen_header() {
    // The codex shape, and the lane this ingress exists to serve: codex
    // sends `session-id` on every Responses request.
    // Arrange
    let headers = session_headers("session-id", "sid-session-hyphen");

    // Act
    let req = parse_with_headers(&headers, minimal_body());

    // Assert
    assert_eq!(
        req.routectl_internal.inbound_session_key.as_deref(),
        Some("sid-session-hyphen"),
    );
}

#[test]
fn lifts_session_key_from_prompt_cache_key_when_no_header_is_present() {
    // Arrange
    let body = json!({
        "model": "m",
        "input": "hi",
        "prompt_cache_key": "sid-from-body"
    });

    // Act
    let req = parse_with_headers(&HeaderMap::new(), body);

    // Assert: the key is lifted and the forwarded copy survives.
    assert_eq!(
        req.routectl_internal.inbound_session_key.as_deref(),
        Some("sid-from-body"),
    );
    let extras = req.provider_extras.expect("provider_extras present");
    assert_eq!(extras["prompt_cache_key"], "sid-from-body");
}

#[test]
fn a_nested_provider_extras_prompt_cache_key_is_not_body_session_identity() {
    // The Responses wire shape has no `provider_extras` field: an
    // unrecognized top-level key of that name is swept whole, so the cache
    // key ends up nested one level down and is NOT this dialect's body
    // vocabulary. Pinned so the top-level-only reach is deliberate.
    // Arrange
    let body = json!({
        "model": "m",
        "input": "hi",
        "provider_extras": {"prompt_cache_key": "sid-nested"}
    });

    // Act
    let req = parse_with_headers(&HeaderMap::new(), body);

    // Assert
    assert_eq!(req.routectl_internal.inbound_session_key, None);
    let extras = req.provider_extras.expect("provider_extras present");
    assert_eq!(extras["provider_extras"]["prompt_cache_key"], "sid-nested");
}

#[test]
fn header_wins_over_prompt_cache_key_and_leaves_the_forwarded_copy_intact() {
    // Arrange
    let headers = session_headers("session-id", "sid-from-header");
    let body = json!({
        "model": "m",
        "input": "hi",
        "prompt_cache_key": "sid-from-body"
    });

    // Act
    let req = parse_with_headers(&headers, body);

    // Assert: header-then-body precedence, and the cache-partition value
    // reaching the egress is a copy this lift never mutates.
    assert_eq!(
        req.routectl_internal.inbound_session_key.as_deref(),
        Some("sid-from-header"),
    );
    let extras = req.provider_extras.expect("provider_extras present");
    assert_eq!(extras["prompt_cache_key"], "sid-from-body");
}

#[test]
fn header_body_conflict_emits_boolean_warning_without_raw_keys() {
    // Arrange
    let headers = session_headers("session-id", "sid-from-header");
    let body = json!({
        "model": "m",
        "input": "hi",
        "prompt_cache_key": "sid-from-body"
    });

    // Act
    let events = routectl_testkit::capture_events(|| {
        let req = parse_with_headers(&headers, body.clone());
        assert_eq!(
            req.routectl_internal.inbound_session_key.as_deref(),
            Some("sid-from-header"),
        );
    });

    // Assert
    let conflict_event = events
        .iter()
        .find(|e| e.field("session_key_source_conflict").is_some())
        .unwrap_or_else(|| panic!("expected mismatch WARN, got events: {events:?}"));
    assert_eq!(conflict_event.level, tracing::Level::WARN);
    assert_eq!(
        conflict_event.field("session_key_source_conflict"),
        Some("true"),
    );
    for event in &events {
        assert!(
            !event.message.contains("sid-from-header") && !event.message.contains("sid-from-body"),
            "raw session key must never be logged: {event:?}",
        );
        for (_, v) in &event.fields {
            assert!(
                v != "sid-from-header" && v != "sid-from-body",
                "raw session key must never appear in a structured field: {event:?}",
            );
        }
    }
}

#[test]
fn agreeing_header_and_prompt_cache_key_emit_no_conflict_warning() {
    // Arrange
    let headers = session_headers("session-id", "sid-same");
    let body = json!({
        "model": "m",
        "input": "hi",
        "prompt_cache_key": "sid-same"
    });

    // Act
    let events = routectl_testkit::capture_events(|| {
        let req = parse_with_headers(&headers, body.clone());
        assert_eq!(
            req.routectl_internal.inbound_session_key.as_deref(),
            Some("sid-same"),
        );
    });

    // Assert
    assert!(
        !events
            .iter()
            .any(|e| e.field("session_key_source_conflict").is_some()),
        "agreeing sources must not fire the conflict guardrail: {events:?}",
    );
}

#[test]
fn request_without_recognized_identity_yields_no_session_key() {
    // An unlisted header and no prompt_cache_key keeps today's keyless
    // behavior rather than guessing.
    // Arrange
    let headers = session_headers("x-session-affinity", "affinity-only");

    // Act
    let req = parse_with_headers(&headers, minimal_body());

    // Assert
    assert_eq!(req.routectl_internal.inbound_session_key, None);
}

// ---------------------------------------------------------------------------
// An echoed Claude thinking item restores its thinking detail
// ---------------------------------------------------------------------------

#[test]
fn an_echoed_claude_reasoning_item_restores_its_signed_thinking_detail() {
    // Arrange
    let envelope = routectl_core::reasoning_envelope::wrap("anthropic-claude-v1", None, "EqQBsig");
    let body = json!({"model": "m", "input": [
        {"role": "user", "content": "q"},
        {"type": "reasoning", "id": "th_1",
         "summary": [{"type": "summary_text", "text": "weigh it"}],
         "encrypted_content": envelope},
        {"role": "assistant", "content": "a"},
        {"role": "user", "content": "q2"}
    ]});

    // Act
    let req = parse(body);

    // Assert: the thinking and the assistant text are one turn.
    assert_eq!(req.messages.len(), 3, "{:?}", req.messages);
    assert!(matches!(&req.messages[1].content, MessageContent::Text(t) if t == "a"));
    let details = &req.messages[1].reasoning_details;
    assert_eq!(details.len(), 1, "{details:?}");
    assert!(matches!(details[0].kind, ReasoningDetailKind::Text));
    assert_eq!(details[0].id.as_deref(), Some("th_1"));
    assert_eq!(details[0].format.as_deref(), Some("anthropic-claude-v1"));
    assert_eq!(
        details[0].payload,
        json!({"text": "weigh it", "signature": "EqQBsig"})
    );
}

#[test]
fn an_assistant_message_after_native_reasoning_stays_its_own_turn() {
    // Arrange
    let body = json!({"model": "m", "input": [
        {"role": "user", "content": "q"},
        {"type": "reasoning", "id": "rs_1",
         "summary": [{"type": "summary_text", "text": "s"}],
         "encrypted_content": "gAAAAABsig"},
        {"role": "assistant", "content": "a"}
    ]});

    // Act
    let req = parse(body);

    // Assert
    assert_eq!(req.messages.len(), 3, "{:?}", req.messages);
    assert!(matches!(req.messages[1].content, MessageContent::Null));
}

#[cfg(unix)]
#[test]
fn the_responses_egress_helper_keeps_off_an_overriding_cookie_file() {
    use routectl_testkit::cookie_probe::{CookieFileProbe, in_child_with_cookie_override};
    in_child_with_cookie_override(
        module_path!(),
        "the_responses_egress_helper_keeps_off_an_overriding_cookie_file",
        |over, _| {
            // Arrange
            let probe = CookieFileProbe::arm(over);
            let req = parse(json!({"model": "gpt-5", "input": "hi"}));

            // Act
            let _ = responses_egress_body(&req);
            let _ = responses_egress_body_api_key(&req);

            // Assert
            let settle = crate::test_child::COOKIE_PROBE_SETTLE;
            assert!(
                !probe.was_read_within(settle),
                "the override must not be read"
            );
            assert!(
                !probe.was_replaced_within(settle),
                "the override must not be replaced"
            );
        },
    );
}

/// An `input_image` block is an image by url when it has a string
/// `image_url`, else an image by file id when it has a string `file_id`; one
/// with neither names no image and is left out.
#[test]
fn an_input_image_names_its_image_by_url_or_by_file_id() {
    let rows = [
        (
            "file id",
            json!({"file_id": "f_1"}),
            Some(json!({"file_id": "f_1"})),
        ),
        (
            "file id, detail and a null url",
            json!({"file_id": "f_1", "detail": "low", "image_url": null}),
            Some(json!({"file_id": "f_1", "detail": "low"})),
        ),
        (
            "both",
            json!({"file_id": "f_1", "image_url": "https://e/a.png"}),
            Some(json!({"url": "https://e/a.png"})),
        ),
        ("neither", json!({"detail": "low"}), None),
        ("non-string file id", json!({"file_id": 7}), None),
    ];
    for (row, mut block, expected) in rows {
        block["type"] = json!("input_image");
        let input = json!([
            {"type": "message", "role": "user", "content": [block]},
            {"type": "function_call_output", "call_id": "c1", "output": [block]}
        ]);

        let req = parse(json!({"model": "m", "input": input}));

        for message in req.messages.iter() {
            let got = match &message.content {
                MessageContent::Parts(parts) => match &parts[..] {
                    [ContentPart::Known(KnownContentPart::ImageUrl { image_url, .. })] => {
                        Some(image_url.clone())
                    }
                    other => panic!("{row}: expected one image, got {other:?}"),
                },
                MessageContent::Null => None,
                MessageContent::Text(text) => panic!("{row}: unexpected text {text:?}"),
            };
            assert_eq!(got, expected, "{row}, {:?}", message.role);
        }
    }
}
