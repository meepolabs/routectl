use routectl_core::{
    CacheControl, ChatRequest, ContentPart, CustomTool, KnownContentPart, Message, MessageContent,
    RequestProvenance, Role, ToolDef,
};
use serde_json::{Map, Value, json};

use crate::openai_compat::HistoryReasoning;
use crate::openai_compat::dialect::ReasoningDialect;
use crate::openai_compat::request::normalize;

const BILLING_BLOCK: &str = "x-anthropic-billing-header: cc_version=9.9.9; cch=c4rrierfp";

fn members(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), value.clone()))
        .collect()
}

fn text_part(text: &str, extras: Map<String, Value>) -> ContentPart {
    ContentPart::Known(KnownContentPart::Text {
        text: text.into(),
        citations: None,
        cache_control: None,
        extras,
    })
}

fn message(role: Role, content: MessageContent, extras: Map<String, Value>) -> Message {
    Message {
        role,
        content,
        reasoning: None,
        reasoning_details: Vec::new(),
        name: None,
        tool_call_id: None,
        tool_calls: None,
        refusal: None,
        extras,
    }
}

/// A user turn whose message carries `sentinel_message` and whose text part
/// carries `sentinel_part`.
fn carried_user_turn() -> Message {
    message(
        Role::User,
        MessageContent::Parts(vec![text_part(
            "hi",
            members(&[("sentinel_part", json!({"note": "caf\u{e9}"}))]),
        )]),
        members(&[("sentinel_message", json!(1))]),
    )
}

fn request(provenance: RequestProvenance, messages: Vec<Message>) -> ChatRequest {
    let mut req = ChatRequest {
        model: "gpt-4o".into(),
        messages: messages.into(),
        ..Default::default()
    };
    req.routectl_internal.provenance = provenance;
    req
}

fn wire(req: &ChatRequest) -> Value {
    normalize(
        "test",
        req,
        ReasoningDialect::OpenAi,
        HistoryReasoning::Auto,
        None,
    )
    .expect("normalize")
}

#[test]
fn a_chat_request_emits_message_and_part_carriers_on_their_own_slots() {
    for provenance in [RequestProvenance::OpenaiIngress, RequestProvenance::Library] {
        let req = request(provenance, vec![carried_user_turn()]);

        let body = wire(&req);

        let turn = &body["messages"][0];
        assert_eq!(turn["sentinel_message"], json!(1), "{provenance:?}: {body}");
        assert_eq!(
            turn["content"][0]["sentinel_part"],
            json!({"note": "caf\u{e9}"}),
            "{provenance:?}: {body}"
        );
        assert!(
            turn.get("sentinel_part").is_none(),
            "{provenance:?}: {body}"
        );
    }
}

#[test]
fn another_dialects_carriers_never_reach_this_wire() {
    for provenance in [
        RequestProvenance::AnthropicIngress,
        RequestProvenance::ResponsesIngress,
    ] {
        let carried = request(provenance, vec![carried_user_turn()]);
        let mut bare_turn = carried_user_turn();
        bare_turn.extras = Map::new();
        bare_turn.content = MessageContent::Parts(vec![text_part("hi", Map::new())]);
        let bare = request(provenance, vec![bare_turn]);

        assert_eq!(wire(&carried), wire(&bare), "{provenance:?}");
    }
}

#[test]
fn reserved_names_in_carriers_never_override_or_appear() {
    // Arrange: carried members named like typed, managed and dialect-written
    // members, each with its typed value absent or set.
    let part = ContentPart::Known(KnownContentPart::Text {
        text: "typed text".into(),
        citations: None,
        cache_control: Some(CacheControl::ephemeral_5m()),
        extras: members(&[
            ("type", json!("image_url")),
            ("text", json!("carried text")),
            ("cache_control", json!({"type": "ephemeral"})),
            ("citations", json!([1])),
            ("part_note", json!(2)),
        ]),
    });
    let turn = message(
        Role::User,
        MessageContent::Parts(vec![part]),
        members(&[
            ("role", json!("system")),
            ("content", json!("carried content")),
            ("name", json!("forged")),
            ("reasoning_content", json!("forged")),
            ("cache_control", json!({"type": "ephemeral"})),
            ("message_note", json!(1)),
        ]),
    );
    let req = request(RequestProvenance::OpenaiIngress, vec![turn]);

    // Act
    let body = wire(&req);

    // Assert
    let turn = &body["messages"][0];
    assert_eq!(turn["message_note"], json!(1), "premise: merged: {body}");
    assert_eq!(turn["role"], json!("user"), "{body}");
    assert!(turn.get("name").is_none(), "{body}");
    assert!(turn.get("reasoning_content").is_none(), "{body}");
    assert!(turn.get("cache_control").is_none(), "{body}");
    let part = &turn["content"][0];
    assert_eq!(part["part_note"], json!(2), "premise: merged: {body}");
    assert_eq!(part["type"], json!("text"), "{body}");
    assert_eq!(part["text"], json!("typed text"), "{body}");
    assert!(part.get("cache_control").is_none(), "{body}");
    assert!(part.get("citations").is_none(), "{body}");
}

#[test]
fn a_reasoning_content_carrier_never_shadows_the_dialect_rename() {
    let mut turn = message(
        Role::Assistant,
        MessageContent::Text("answer".into()),
        members(&[("reasoning_content", json!("forged"))]),
    );
    turn.reasoning = Some("typed reasoning".into());
    let req = request(
        RequestProvenance::OpenaiIngress,
        vec![
            message(Role::User, MessageContent::Text("q".into()), Map::new()),
            turn,
        ],
    );

    let body = normalize(
        "test",
        &req,
        ReasoningDialect::DeepSeek,
        HistoryReasoning::Preserve,
        None,
    )
    .expect("normalize");

    assert_eq!(
        body["messages"][1]["reasoning_content"],
        json!("typed reasoning"),
        "{body}"
    );
}

#[test]
fn carriers_survive_the_system_turn_reserialization() {
    // A system turn holding the billing block makes the egress re-serialize
    // `messages`; the carried members must come back on that pass too.
    let system = message(
        Role::System,
        MessageContent::Parts(vec![
            text_part(BILLING_BLOCK, Map::new()),
            text_part("be brief", members(&[("sentinel_system_part", json!(3))])),
        ]),
        members(&[("sentinel_system", json!(4))]),
    );
    let req = request(
        RequestProvenance::OpenaiIngress,
        vec![system, carried_user_turn()],
    );

    let body = wire(&req);

    let messages = &body["messages"];
    assert!(!body.to_string().contains("c4rrierfp"), "premise: withheld");
    assert_eq!(messages[0]["sentinel_system"], json!(4), "{body}");
    assert_eq!(
        messages[0]["content"][0]["sentinel_system_part"],
        json!(3),
        "{body}"
    );
    assert_eq!(messages[1]["sentinel_message"], json!(1), "{body}");
    assert_eq!(
        messages[1]["content"][0]["sentinel_part"],
        json!({"note": "caf\u{e9}"})
    );
}

#[test]
fn a_carrier_free_chat_request_serializes_exactly_as_before() {
    let turn = message(
        Role::User,
        MessageContent::Parts(vec![text_part("hi", Map::new())]),
        Map::new(),
    );
    let messages = vec![turn];
    let mut slots = serde_json::to_value(&messages).unwrap();
    let before = serde_json::to_vec(&slots).unwrap();

    super::emit(&mut slots, &messages);

    assert_eq!(serde_json::to_vec(&slots).unwrap(), before);
}

#[test]
fn a_chat_message_level_cache_control_member_is_withheld_and_declared_removed() {
    use routectl_core::wire_check::{EditKind, EditSite, Leg, WireTap};

    // Arrange
    let marked = message(
        Role::User,
        MessageContent::Text("hi".into()),
        members(&[("cache_control", json!({"type": "ephemeral"}))]),
    );
    let declared = |req: &ChatRequest| {
        let mut req = req.clone();
        let tap = WireTap::default();
        req.routectl_internal.wire_tap = Some(tap.clone());
        let body = wire(&req);
        let edits: Vec<_> = tap
            .take_request()
            .edits(Leg::Request)
            .iter()
            .map(|e| (e.site(), e.path().to_owned(), e.kind()))
            .collect();
        (body, edits)
    };
    let marker = (
        EditSite::CacheMarkerStrip,
        "/messages/*/cache_control".to_owned(),
        EditKind::Remove,
    );

    // Act
    let (body, edits) = declared(&request(RequestProvenance::OpenaiIngress, vec![marked]));
    let (_, control) = declared(&request(
        RequestProvenance::OpenaiIngress,
        vec![carried_user_turn()],
    ));

    // Assert
    assert!(body["messages"][0].get("cache_control").is_none(), "{body}");
    assert!(edits.contains(&marker), "{edits:?}");
    assert!(!control.contains(&marker), "{control:?}");
}

#[test]
fn a_chat_history_is_sent_as_written_apart_from_cache_markers() {
    // Arrange
    let history = json!([
        {"role": "user", "name": "alice", "content": [
            {"type": "text", "text": "compare these"},
            {"type": "image_url",
             "image_url": {"url": "data:image/png;base64,iVBORw0KGgo=", "detail": "high"}},
        ]},
        {"role": "assistant", "content": "checking both", "tool_calls": [
            {"id": "call_b", "type": "function",
             "function": {"name": "lookup", "arguments": "{\"city\": \"Oslo\"}"}},
            {"id": "call_a", "type": "function",
             "function": {"name": "lookup", "arguments": "{\"city\": \"Bergen\"}"}},
        ]},
        {"role": "tool", "tool_call_id": "call_b", "content": "rain"},
        {"role": "tool", "tool_call_id": "call_a", "content": "sun"},
        {"role": "assistant", "content": "partial", "refusal": "I cannot continue."},
        {"role": "user", "content": "why?"},
    ]);
    let mut marked = history.clone();
    marked[0]["content"][0]["cache_control"] = json!({"type": "ephemeral"});

    for (name, sent) in [("as written", &history), ("with a cache marker", &marked)] {
        let messages: Vec<Message> =
            serde_json::from_value(sent.clone()).expect("fixture is a canonical history");

        // Act
        let body = wire(&request(RequestProvenance::OpenaiIngress, messages));

        // Assert
        assert_eq!(body["messages"], history, "{name}");
    }
}

fn foreign_extra_count() -> u64 {
    crate::translation_drop_metrics::translation_drop_snapshot()
        .into_iter()
        .find(|e| e.lane == crate::openai_compat::LANE && e.drop_class == "foreign_dialect_extra")
        .map_or(0, |e| e.drop_count)
}

/// What one request declaring `tools` sent, counted, declared and logged.
struct SentTools {
    tools: Value,
    count: u64,
    removed: Vec<String>,
    logged: String,
}

fn send_tools(provenance: RequestProvenance, tools: &Value) -> SentTools {
    send_parsed(
        provenance,
        serde_json::from_value(tools.clone()).expect("the tools parse"),
    )
}

fn send_parsed(provenance: RequestProvenance, tools: Vec<ToolDef>) -> SentTools {
    use routectl_core::wire_check::{EditKind, EditSite, Leg, WireTap};

    let turn = message(Role::User, MessageContent::Text("hi".into()), Map::new());
    let mut req = request(provenance, vec![turn]);
    req.tools = Some(tools);
    let tap = WireTap::default();
    req.routectl_internal.wire_tap = Some(tap.clone());

    let before = foreign_extra_count();
    let mut body = Value::Null;
    let events = routectl_testkit::capture_events(|| body = wire(&req));
    SentTools {
        tools: body["tools"].clone(),
        count: foreign_extra_count() - before,
        removed: tap
            .take_request()
            .edits(Leg::Request)
            .iter()
            .filter(|e| e.site() == EditSite::ManagedExtrasStrip && e.kind() == EditKind::Remove)
            .map(|e| e.path().to_string())
            .collect(),
        logged: format!("{events:?}"),
    }
}

/// Every origin whose tools take the canonical `ToolDef` parse.
const CANONICAL_TOOL_ORIGINS: [RequestProvenance; 3] = [
    RequestProvenance::OpenaiIngress,
    RequestProvenance::Library,
    RequestProvenance::AnthropicIngress,
];

#[test]
fn a_named_tools_member_with_no_chat_slot_is_left_out_declared_and_counted_once() {
    let sent_as = json!([{"type": "function", "function": {
        "name": "top_marker", "parameters": {"type": "object"}}}]);
    let named = |members: Value| {
        let mut tool = json!({"type": "custom", "name": "top_marker",
                              "input_schema": {"type": "object"}});
        for (key, value) in members.as_object().expect("members") {
            tool[key] = value.clone();
        }
        tool
    };
    let rows = [
        (
            "a freeform body",
            json!({"custom": {"name": "inner_marker", "format": {"type": "text"}}}),
            vec!["custom"],
        ),
        (
            "an unknown member",
            json!({"zz_member": "inner_marker"}),
            vec!["zz_member"],
        ),
        (
            "a deferred-loading hint",
            json!({"defer_loading": true}),
            vec!["defer_loading"],
        ),
        (
            "several at once",
            json!({"custom": {"name": "inner_marker"}, "defer_loading": true, "zz_member": 1}),
            vec!["custom", "defer_loading", "zz_member"],
        ),
    ];
    for provenance in CANONICAL_TOOL_ORIGINS {
        for (row, members, unsent) in &rows {
            // The shared foreign-dialect withhold declares by pattern.
            let is_foreign = provenance == RequestProvenance::AnthropicIngress;
            let mut expected: Vec<String> = unsent
                .iter()
                .map(|key| match *key {
                    "defer_loading" => format!("/tools/0/{key}"),
                    _ if is_foreign => format!("/tools/*/{key}"),
                    _ => format!("/tools/0/{key}"),
                })
                .collect();
            expected.sort_unstable();

            // Act
            let mut sent = send_tools(provenance, &json!([named(members.clone())]));

            // Assert
            sent.removed.sort_unstable();
            assert_eq!(sent.tools, sent_as, "{provenance:?}, {row}");
            assert_eq!(sent.count, 1, "{provenance:?}, {row}");
            assert_eq!(sent.removed, expected, "{provenance:?}, {row}");
            for content in ["top_marker", "inner_marker"] {
                assert!(
                    !sent.logged.contains(content),
                    "{provenance:?}, {row}: {}",
                    sent.logged
                );
            }
        }
    }
}

#[test]
fn two_tools_with_unsent_members_count_one_request_and_declare_each_tool() {
    let tool = |name: &str| json!({"type": "custom", "name": name, "custom": {"name": "inner"}});

    let sent = send_tools(
        RequestProvenance::OpenaiIngress,
        &json!([tool("a"), tool("b")]),
    );

    assert_eq!(sent.tools.as_array().map(Vec::len), Some(2));
    assert_eq!(sent.count, 1);
    assert_eq!(sent.removed, ["/tools/0/custom", "/tools/1/custom"]);
}

#[test]
fn a_chat_clients_tools_that_lose_no_member_are_neither_counted_nor_declared() {
    let function = json!({"type": "function", "zz_outer": 1, "defer_loading": true,
                          "function": {"name": "f", "zz_inner": 2}});
    let freeform = json!({"type": "custom", "zz_outer": 1,
                          "custom": {"name": "free", "zz_inner": 2}});
    let rows = [
        ("a function", function.clone(), function),
        ("a freeform tool", freeform.clone(), freeform),
        (
            "a named custom tool",
            json!({"type": "custom", "name": "top", "description": "d", "strict": true,
                   "input_schema": {"type": "object"}}),
            json!({"type": "function", "function": {"name": "top", "description": "d",
                   "strict": true, "parameters": {"type": "object"}}}),
        ),
    ];
    for (row, tool, expected) in rows {
        let sent = send_tools(RequestProvenance::OpenaiIngress, &json!([tool]));

        assert_eq!(sent.tools, json!([expected]), "{row}");
        assert_eq!(sent.count, 0, "{row}");
        assert_eq!(sent.removed, Vec::<String>::new(), "{row}");
    }
}

#[test]
fn a_responses_clients_function_members_are_declared_and_counted_only_once() {
    let function = json!({"type": "function", "name": "f", "parameters": {"type": "object"},
                          "defer_loading": true, "custom": {"name": "inner"}});
    let parsed = CustomTool::from_responses_function(&function).expect("a Responses function");

    let sent = send_parsed(
        RequestProvenance::ResponsesIngress,
        vec![ToolDef::Custom(parsed)],
    );

    assert_eq!(
        sent.tools,
        json!([{"type": "function",
                "function": {"name": "f", "parameters": {"type": "object"}}}])
    );
    assert_eq!(sent.count, 1);
    assert_eq!(sent.removed, ["/tools/*/custom", "/tools/*/defer_loading"]);
}
