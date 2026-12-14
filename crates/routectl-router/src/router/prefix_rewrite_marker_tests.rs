//! Cache markers and the prefix fingerprint: a caller that moves its
//! breakpoint between turns has not changed the prefix, while a content edit
//! beside a marker still has.

use super::*;
use routectl_core::{CacheControl, Role};
use serde_json::json;
use std::sync::Arc;

fn marked_text_msg(text: &str, marked: bool) -> Message {
    Message {
        refusal: None,
        role: Role::User,
        content: MessageContent::Parts(vec![ContentPart::Known(KnownContentPart::Text {
            text: text.into(),
            citations: None,
            cache_control: marked.then(CacheControl::ephemeral_5m),
            extras: serde_json::Map::new(),
        })]),
        reasoning: None,
        reasoning_details: vec![],
        name: None,
        tool_call_id: None,
        tool_calls: None,
        extras: serde_json::Map::new(),
    }
}

/// A request over `texts` whose message at each index in `marked` carries a
/// cache marker on its text block.
fn req_marked_at(texts: &[&str], marked: &[usize]) -> ChatRequest {
    ChatRequest {
        model: "opus".into(),
        messages: texts
            .iter()
            .enumerate()
            .map(|(i, t)| marked_text_msg(t, marked.contains(&i)))
            .collect(),
        system: Some(SystemContent::Text("You are helpful.".into())),
        ..ChatRequest::default()
    }
}

const TURN_N: [&str; 4] = ["a", "b", "c", "d"];
const TURN_N_PLUS_1: [&str; 6] = ["a", "b", "c", "d", "e", "f"];

fn custom_tool(cache_control: Option<CacheControl>) -> ToolDef {
    ToolDef::Custom(CustomTool {
        name: "grep".into(),
        description: None,
        input_schema: json!({"type": "object"}),
        cache_control,
        defer_loading: None,
        strict: None,
        type_tag: None,
        extras: serde_json::Map::new(),
        chat_function: None,
    })
}

fn builtin_tool(marked: bool) -> ToolDef {
    let mut value = json!({"type": "web_search_20250305", "name": "web_search"});
    if marked {
        value["cache_control"] = json!({"type": "ephemeral"});
    }
    ToolDef::Other(value)
}

fn system_blocks(cache_control: Option<CacheControl>) -> Option<SystemContent> {
    Some(SystemContent::Blocks(vec![SystemBlock {
        kind: "text".into(),
        text: "You are helpful.".into(),
        cache_control,
        citations: None,
        extras: serde_json::Map::new(),
    }]))
}

fn tool_result(cache_control: Option<CacheControl>, nested_marked: bool) -> ContentPart {
    let mut block = json!({"type": "text", "text": "out"});
    if nested_marked {
        block["cache_control"] = json!({"type": "ephemeral"});
    }
    ContentPart::Known(KnownContentPart::ToolResult {
        tool_use_id: "t1".into(),
        content: json!([block]),
        is_error: None,
        cache_control,
        extras: serde_json::Map::new(),
    })
}

fn other_part(cache_control: Option<CacheControl>) -> ContentPart {
    ContentPart::Other {
        type_tag: "future_block".into(),
        cache_control,
        extras: serde_json::Map::new(),
    }
}

/// `base` with its first (prefix) message's content replaced by `parts`.
fn with_first_parts(base: &ChatRequest, parts: Vec<ContentPart>) -> ChatRequest {
    let mut req = base.clone();
    Arc::make_mut(&mut req.messages)[0].content = MessageContent::Parts(parts);
    req
}

#[test]
fn a_marker_moved_off_a_prefix_message_leaves_the_old_region_fingerprint_unchanged() {
    // Arrange: turn N marks message 2; turn N+1 marks message 4 and leaves
    // message 2 unmarked. Message 2 sits inside turn N's prefix.
    let turn_n = req_marked_at(&TURN_N, &[2]);
    let turn_n_plus_1 = req_marked_at(&TURN_N_PLUS_1, &[4]);
    let (prev_len, prev_fp) = fingerprint_prefix(&turn_n);

    // Act
    let old_region = fingerprint_prefix_at(&turn_n_plus_1, prev_len);

    // Assert
    assert_eq!(prev_len, 3);
    assert_eq!(old_region, prev_fp);
}

#[test]
fn fingerprint_ignores_a_marker_on_every_prefix_node() {
    // Arrange: (case, unmarked, marked); each pair differs only in one cache
    // marker on one node of the prefix.
    let base = unmarked_req();
    let cc = || Some(CacheControl::ephemeral_5m());
    let cases: [(&str, ChatRequest, ChatRequest); 6] = [
        (
            "custom tool",
            ChatRequest {
                tools: Some(vec![custom_tool(None)]),
                ..base.clone()
            },
            ChatRequest {
                tools: Some(vec![custom_tool(cc())]),
                ..base.clone()
            },
        ),
        (
            "built-in tool",
            ChatRequest {
                tools: Some(vec![builtin_tool(false)]),
                ..base.clone()
            },
            ChatRequest {
                tools: Some(vec![builtin_tool(true)]),
                ..base.clone()
            },
        ),
        (
            "system block",
            ChatRequest {
                system: system_blocks(None),
                ..base.clone()
            },
            ChatRequest {
                system: system_blocks(cc()),
                ..base.clone()
            },
        ),
        (
            "tool result block",
            with_first_parts(&base, vec![tool_result(None, false)]),
            with_first_parts(&base, vec![tool_result(cc(), false)]),
        ),
        (
            "block nested in a tool result",
            with_first_parts(&base, vec![tool_result(None, false)]),
            with_first_parts(&base, vec![tool_result(None, true)]),
        ),
        (
            "forward-compat part",
            with_first_parts(&base, vec![other_part(None)]),
            with_first_parts(&base, vec![other_part(cc())]),
        ),
    ];

    // Act
    let moved: Vec<&str> = cases
        .iter()
        .filter(|(_, unmarked, marked)| fingerprint_prefix(unmarked) != fingerprint_prefix(marked))
        .map(|(name, _, _)| *name)
        .collect();

    // Assert
    assert!(
        moved.is_empty(),
        "a marker moved the fingerprint: {moved:?}"
    );
}

fn unmarked_req() -> ChatRequest {
    req_marked_at(&["a", "b", "c"], &[])
}

#[test]
fn fingerprint_still_sees_each_node_beside_its_marker() {
    // Arrange: (case, marked, marked with one content byte changed). The
    // positive control for the marker table: stripping must not blank the
    // node it strips from.
    let base = unmarked_req();
    let cc = || Some(CacheControl::ephemeral_5m());
    let renamed_tool = |tool: ToolDef| match tool {
        ToolDef::Custom(tool) => ToolDef::Custom(CustomTool {
            name: "grep2".into(),
            ..tool
        }),
        ToolDef::Other(mut value) => {
            value["name"] = json!("web_search2");
            ToolDef::Other(value)
        }
    };
    let edited_system = |system: Option<SystemContent>| match system {
        Some(SystemContent::Blocks(blocks)) => Some(SystemContent::Blocks(
            blocks
                .into_iter()
                .map(|block| SystemBlock {
                    text: "You are terse.".into(),
                    ..block
                })
                .collect(),
        )),
        other => other,
    };
    let cases: [(&str, ChatRequest, ChatRequest); 4] = [
        (
            "text block",
            req_marked_at(&["a", "b", "c"], &[0]),
            req_marked_at(&["A", "b", "c"], &[0]),
        ),
        (
            "custom tool",
            ChatRequest {
                tools: Some(vec![custom_tool(cc())]),
                ..base.clone()
            },
            ChatRequest {
                tools: Some(vec![renamed_tool(custom_tool(cc()))]),
                ..base.clone()
            },
        ),
        (
            "built-in tool",
            ChatRequest {
                tools: Some(vec![builtin_tool(true)]),
                ..base.clone()
            },
            ChatRequest {
                tools: Some(vec![renamed_tool(builtin_tool(true))]),
                ..base.clone()
            },
        ),
        (
            "system block",
            ChatRequest {
                system: system_blocks(cc()),
                ..base.clone()
            },
            ChatRequest {
                system: edited_system(system_blocks(cc())),
                ..base.clone()
            },
        ),
    ];

    // Act
    let blind: Vec<&str> = cases
        .iter()
        .filter(|(_, marked, edited)| fingerprint_prefix(marked) == fingerprint_prefix(edited))
        .map(|(name, _, _)| *name)
        .collect();

    // Assert
    assert!(
        blind.is_empty(),
        "an edit beside a marker went unseen: {blind:?}"
    );
}

#[test]
fn a_moving_marker_with_no_other_change_is_a_stable_turn() {
    // Arrange
    let store = PrefixRewriteStore::new();
    store.observe("sess-m", &req_marked_at(&TURN_N, &[2]));

    // Act
    let out = store.observe("sess-m", &req_marked_at(&TURN_N_PLUS_1, &[4]));

    // Assert
    assert_eq!(out.event, Some(EpochEvent::Stable));
    assert_eq!(out.epoch, 0);
}

#[test]
fn a_content_edit_under_a_moving_marker_is_still_a_rewrite() {
    // Arrange
    let store = PrefixRewriteStore::new();
    store.observe("sess-m", &req_marked_at(&TURN_N, &[2]));
    let mut edited = TURN_N_PLUS_1;
    edited[1] = "B";

    // Act
    let out = store.observe("sess-m", &req_marked_at(&edited, &[4]));

    // Assert
    assert_eq!(out.event, Some(EpochEvent::Rewritten));
    assert_eq!(out.epoch, 1);
}
