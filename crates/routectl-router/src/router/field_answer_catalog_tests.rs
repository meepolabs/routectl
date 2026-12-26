//! Which learned refusals outside the field namespace the chain filter can act
//! on: [`request_can_yield`] against the keys the dispatch path really derives
//! from a request that uses each capability.
//!
//! This covers the key vocabulary only. No lane is involved, so it says nothing
//! of what a target is sent or which one serves; the per-lane tables of
//! `hosted_search_routing_tests.rs` and `freeform_routing_tests.rs` do.

use routectl_core::capability::WELL_KNOWN_CAPABILITY_KEYS;
use routectl_core::{
    CacheControl, ChatRequest, ContentPart, Message, MessageContent, ReasoningConfig,
    ReasoningDetail, ReasoningDetailKind, Role, ToolDef,
};
use serde_json::{Value, json};

use crate::feature_keys::request_can_yield;
use crate::router::field_repair::{FieldRepairTable, request_feature_keys};

fn turn(role: Role, content: MessageContent) -> Message {
    Message {
        refusal: None,
        role,
        content,
        reasoning: None,
        reasoning_details: vec![],
        name: None,
        tool_call_id: None,
        tool_calls: None,
        extras: serde_json::Map::new(),
    }
}

fn with_tool(tool: Value) -> ChatRequest {
    ChatRequest {
        tools: Some(vec![ToolDef::Other(tool)]),
        ..Default::default()
    }
}

fn with_turns(turns: Vec<Message>) -> ChatRequest {
    ChatRequest {
        messages: turns.into(),
        ..Default::default()
    }
}

fn tool_change_turn() -> Message {
    let parts: Vec<ContentPart> = serde_json::from_value(json!([
        {"type": "tool_addition", "tools": [{"name": "lookup"}]},
    ]))
    .expect("client blocks decode");
    turn(Role::System, MessageContent::Parts(parts))
}

fn replayed_reasoning() -> ChatRequest {
    let mut answer = turn(Role::Assistant, MessageContent::Text("prior".into()));
    answer.reasoning_details = vec![ReasoningDetail {
        kind: ReasoningDetailKind::Encrypted,
        id: Some("rs_1".into()),
        format: Some("codex-oauth".into()),
        index: None,
        payload: json!({"encrypted_content": "opaque"}),
    }];
    with_turns(vec![answer])
}

/// Each key a learned entry can hold, with a request that uses the capability
/// it names, and whether the filter reads the key off that request.
fn keys_and_requests() -> Vec<(String, ChatRequest, bool)> {
    let own = |key: &str, req, yields| (key.to_string(), req, yields);
    vec![
        own(
            "web_search",
            with_tool(json!({"type": "web_search_20250305"})),
            true,
        ),
        own(
            "computer_use",
            with_tool(json!({"type": "computer_20250124"})),
            true,
        ),
        own(
            "advisor",
            with_tool(json!({"type": "advisor", "name": "advisor"})),
            true,
        ),
        own(
            "custom",
            with_tool(json!({"type": "custom", "name": "f"})),
            true,
        ),
        own(
            "an_unmodeled_tool",
            with_tool(json!({"type": "an_unmodeled_tool"})),
            true,
        ),
        own(
            "structured_output",
            ChatRequest {
                response_format: Some(json!({"type": "json_object"})),
                ..Default::default()
            },
            true,
        ),
        own(
            "forced_tool_choice",
            ChatRequest {
                tool_choice: Some(json!({"type": "any"})),
                ..Default::default()
            },
            true,
        ),
        own("tool_changes", with_turns(vec![tool_change_turn()]), true),
        own(
            "web_search_20250305",
            with_tool(json!({"type": "web_search_20250305"})),
            false,
        ),
        own(
            "thinking",
            ChatRequest {
                reasoning: Some(ReasoningConfig {
                    enabled: Some(true),
                    ..Default::default()
                }),
                ..Default::default()
            },
            false,
        ),
        own(
            "prompt_caching",
            ChatRequest {
                cache_control: Some(CacheControl::ephemeral_5m()),
                ..Default::default()
            },
            false,
        ),
        own("reasoning_replay", replayed_reasoning(), false),
        own("reasoning_replay:codex", replayed_reasoning(), false),
        own(
            "prefill",
            with_turns(vec![turn(
                Role::Assistant,
                MessageContent::Text("{".into()),
            )]),
            false,
        ),
        own(
            "context_management",
            ChatRequest {
                anthropic_beta: vec!["context-management-2025-06-27".into()],
                provider_extras: Some(json!({"context_management": {"edits": []}})),
                ..Default::default()
            },
            false,
        ),
        own("model_access", ChatRequest::default(), false),
        own(
            &crate::beta_capability::beta_capability_key("some-flag-2026-01-01")
                .expect("a well-formed flag"),
            ChatRequest {
                anthropic_beta: vec!["some-flag-2026-01-01".into()],
                ..Default::default()
            },
            false,
        ),
    ]
}

/// Mutation checks: drop a name from `NOT_REQUEST_KEYS` -> red on its row;
/// compare the whole key there in place of its namespace -> red on the
/// qualified replay row.
#[test]
fn a_key_counts_as_seen_exactly_when_a_request_using_it_yields_it() {
    let rows = keys_and_requests();
    for known in WELL_KNOWN_CAPABILITY_KEYS {
        assert!(
            rows.iter().any(|(key, _, _)| key == known),
            "no row for {known}"
        );
    }
    for (key, req, yields) in rows {
        let derived = request_feature_keys(FieldRepairTable::grounded_only(), &req);

        assert_eq!(derived.contains(&key), yields, "{key}: derived {derived:?}");
        assert_eq!(request_can_yield(&key), yields, "{key}");
    }
}
