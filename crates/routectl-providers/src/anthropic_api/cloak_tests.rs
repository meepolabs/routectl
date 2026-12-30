use super::*;

use serde_json::json;

fn identity() -> ClaudeCodeIdentity {
    ClaudeCodeIdentity {
        session_id: "sess-123".into(),
        device_id: "a".repeat(64),
        account_uuid: "11111111-2222-3333-4444-555555555555".into(),
    }
}

// -- billing strip -----------------------------------------------------

#[test]
fn strip_removes_billing_block_keeps_others() {
    // Arrange
    let mut body = json!({
        "system": [
            {"type": "text", "text": "x-anthropic-billing-header: v=1; cch=abcde;"},
            {"type": "text", "text": "you are helpful"},
        ]
    });

    // Act
    strip_billing_block(&mut body);

    // Assert
    let arr = body["system"].as_array().expect("system is array");
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["text"], "you are helpful");
}

#[test]
fn strip_leaves_array_without_billing_unchanged() {
    // Arrange
    let mut body = json!({
        "system": [{"type": "text", "text": "you are helpful"}]
    });
    let before = body.clone();

    // Act
    strip_billing_block(&mut body);

    // Assert
    assert_eq!(body, before);
}

#[test]
fn strip_removes_pure_string_billing_system() {
    // Arrange
    let mut body = json!({"system": "x-anthropic-billing-header: v=1"});

    // Act
    strip_billing_block(&mut body);

    // Assert
    assert!(
        body.get("system").is_none(),
        "pure-billing string system must be removed"
    );
}

#[test]
fn strip_runs_even_with_genuine_cc_marker_present() {
    // Arrange: the interactive identity marker is present, but the
    // billing block must still be stripped.
    let mut body = json!({
        "system": [
            {"type": "text", "text": INTERACTIVE_IDENTITY_LINE},
            {"type": "text", "text": "x-anthropic-billing-header: v=1; cch=abcde;"},
        ]
    });

    // Act
    strip_billing_block(&mut body);

    // Assert
    let arr = body["system"].as_array().expect("system is array");
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["text"], INTERACTIVE_IDENTITY_LINE);
}

// -- system relocation (non-CC) ----------------------------------------

fn reminder_text(inner: &str) -> String {
    format!("{SYSTEM_REMINDER_OPEN}\n{inner}\n{SYSTEM_REMINDER_CLOSE}")
}

#[test]
fn relocate_string_system_sets_identity_only_and_moves_to_first_user() {
    // Arrange: non-CC body, client system as a String, one user message.
    let mut body = json!({
        "system": "client system prompt",
        "messages": [{"role": "user", "content": "hello"}]
    });

    // Act
    let _ = relocate_client_system(&mut body, false).expect("relocates");

    // Assert: system is identity-only; first user content[0] is the
    // reminder wrapping the original string, content[1] the original text.
    let sys = body["system"].as_array().expect("system is array");
    assert_eq!(sys.len(), 1);
    assert_eq!(sys[0]["text"], INTERACTIVE_IDENTITY_LINE);
    let content = body["messages"][0]["content"]
        .as_array()
        .expect("content promoted to array");
    assert_eq!(content[0]["text"], reminder_text("client system prompt"));
    assert_eq!(content[1]["text"], "hello");
}

#[test]
fn relocate_array_system_joins_blocks_into_one_reminder() {
    // Arrange: client system as an array of two text blocks.
    let mut body = json!({
        "system": [
            {"type": "text", "text": "first block"},
            {"type": "text", "text": "second block"},
        ],
        "messages": [{"role": "user", "content": [{"type": "text", "text": "hi"}]}]
    });

    // Act
    let _ = relocate_client_system(&mut body, false).expect("relocates");

    // Assert: identity-only system; reminder joins both blocks' text.
    let sys = body["system"].as_array().expect("system is array");
    assert_eq!(sys.len(), 1);
    assert_eq!(sys[0]["text"], INTERACTIVE_IDENTITY_LINE);
    let content = body["messages"][0]["content"]
        .as_array()
        .expect("content promoted to array");
    assert_eq!(
        content[0]["text"],
        reminder_text("first block\n\nsecond block")
    );
    assert_eq!(content[1]["text"], "hi");
}

#[test]
fn strict_mode_drops_client_system_and_leaves_user_message_unchanged() {
    // Arrange: strict mode set, client system present, a user message.
    let mut body = json!({
        "system": "client system prompt",
        "messages": [{"role": "user", "content": "hello"}]
    });

    // Act
    let _ = relocate_client_system(&mut body, true).expect("relocates");

    // Assert: identity-only system; user message untouched, no reminder.
    let sys = body["system"].as_array().expect("system is array");
    assert_eq!(sys.len(), 1);
    assert_eq!(sys[0]["text"], INTERACTIVE_IDENTITY_LINE);
    assert_eq!(body["messages"][0]["content"], "hello");
}

/// A `role: "system"` turn in `messages[]` is a second carrier of client
/// system directives, so the non-CC relocation captures it and the turn
/// leaves the array. A turn after the conversation started is an instruction
/// at its position: its text lands in the user message beside it, as a
/// reminder of its own, and the first user message carries only the system
/// prompt.
#[test]
fn relocate_moves_a_later_system_turn_into_the_adjacent_user_message() {
    // Arrange
    let mut body = json!({
        "system": "client system prompt",
        "messages": [
            {"role": "user", "content": "hello"},
            {"role": "assistant", "content": "ok"},
            {"role": "user", "content": "go on"},
            {"role": "system", "content": "mid-conversation directive"},
            {"role": "assistant", "content": "done"},
        ]
    });

    // Act
    let _ = relocate_client_system(&mut body, false).expect("relocates");

    // Assert
    assert_eq!(
        body["messages"],
        json!([
            {"role": "user", "content": [
                {"type": "text", "text": reminder_text("client system prompt")},
                {"type": "text", "text": "hello"},
            ]},
            {"role": "assistant", "content": "ok"},
            {"role": "user", "content": [
                {"type": "text", "text": "go on"},
                {"type": "text", "text": reminder_text("mid-conversation directive")},
            ]},
            {"role": "assistant", "content": "done"},
        ])
    );
}

/// Where a later run lands, by its neighbors: appended to a preceding user
/// message (a tool_result one included), else after the tool_result blocks
/// that open the next user message; with no user neighbor it folds into the
/// first user message's reminder, after the system prompt.
#[test]
fn a_later_system_turn_lands_beside_its_user_neighbor() {
    let note = || json!({"role": "system", "content": "note"});
    let result = || json!({"type": "tool_result", "tool_use_id": "t1", "content": "r"});
    let call = || {
        json!({"role": "assistant", "content": [
            {"type": "tool_use", "id": "t1", "name": "mcp__x", "input": {}},
        ]})
    };
    let rows: [(&str, Value, Value); 4] = [
        (
            "after a tool_result user message",
            json!([{"role": "user", "content": "hi"}, call(),
                   {"role": "user", "content": [result()]}, note(),
                   {"role": "assistant", "content": "ok"}]),
            json!([
                {"role": "user", "content": [
                    {"type": "text", "text": reminder_text("rules")},
                    {"type": "text", "text": "hi"},
                ]},
                call(),
                {"role": "user", "content": [result(), {"type": "text", "text": reminder_text("note")}]},
                {"role": "assistant", "content": "ok"},
            ]),
        ),
        (
            "before a user message opening with a tool_result",
            json!([{"role": "user", "content": "hi"}, call(), note(),
                   {"role": "user", "content": [result(), {"type": "text", "text": "more"}]}]),
            json!([
                {"role": "user", "content": [
                    {"type": "text", "text": reminder_text("rules")},
                    {"type": "text", "text": "hi"},
                ]},
                call(),
                {"role": "user", "content": [
                    result(),
                    {"type": "text", "text": reminder_text("note")},
                    {"type": "text", "text": "more"},
                ]},
            ]),
        ),
        (
            "a run of two before a string user message",
            json!([{"role": "user", "content": "hi"}, {"role": "assistant", "content": "ok"},
                   note(), {"role": "system", "content": "second"},
                   {"role": "user", "content": "next"}]),
            json!([
                {"role": "user", "content": [
                    {"type": "text", "text": reminder_text("rules")},
                    {"type": "text", "text": "hi"},
                ]},
                {"role": "assistant", "content": "ok"},
                {"role": "user", "content": [
                    {"type": "text", "text": reminder_text("note\n\nsecond")},
                    {"type": "text", "text": "next"},
                ]},
            ]),
        ),
        (
            "trailing after an assistant turn: no user neighbor",
            json!([{"role": "user", "content": "hi"}, {"role": "assistant", "content": "ok"}, note()]),
            json!([
                {"role": "user", "content": [
                    {"type": "text", "text": reminder_text("rules\n\nnote")},
                    {"type": "text", "text": "hi"},
                ]},
                {"role": "assistant", "content": "ok"},
            ]),
        ),
    ];
    for (name, messages, expected) in rows {
        // Arrange
        let mut body = json!({"system": "rules", "messages": messages});

        // Act
        let _ = relocate_client_system(&mut body, false).expect("relocates");

        // Assert
        assert_eq!(body["messages"], expected, "{name}");
    }
}

/// The identity-only `system` and the first user message's reminder are the
/// same bytes whether a later system turn is absent, added, or changed, so
/// the cached prefix through the first user message holds.
#[test]
fn a_later_system_turn_leaves_the_relocated_prefix_byte_identical() {
    let with_later = |later: Option<&str>| {
        let mut messages = vec![
            json!({"role": "system", "content": "leading rules"}),
            json!({"role": "user", "content": "hello"}),
            json!({"role": "assistant", "content": "ok"}),
        ];
        if let Some(text) = later {
            messages.push(json!({"role": "system", "content": text}));
        }
        messages.push(json!({"role": "user", "content": "go on"}));
        json!({"system": "client system prompt", "messages": messages})
    };
    let prefix = |mut body: Value| {
        let _ = relocate_client_system(&mut body, false).expect("relocates");
        serde_json::to_string(&json!([body["system"], body["messages"][0]])).expect("serializes")
    };

    let absent = prefix(with_later(None));
    let added = prefix(with_later(Some("switched models")));
    let changed = prefix(with_later(Some("switched models again")));

    assert!(
        absent.contains("client system prompt\\n\\nleading rules"),
        "the leading run joins the system prompt: {absent}"
    );
    assert_eq!(added, absent);
    assert_eq!(changed, absent);
}

/// Strict mode keeps its contract for the new carrier: the turn is removed
/// from `messages[]` and its content is dropped rather than relocated.
#[test]
fn strict_mode_drops_a_messages_system_turn_without_a_reminder() {
    // Arrange
    let mut body = json!({
        "messages": [
            {"role": "user", "content": "hello"},
            {"role": "system", "content": "mid-conversation directive"},
        ]
    });

    // Act
    let _ = relocate_client_system(&mut body, true).expect("relocates");

    // Assert
    let msgs = body["messages"].as_array().expect("messages array");
    assert_eq!(msgs.len(), 1, "the system turn is removed: {body}");
    assert_eq!(msgs[0]["content"], "hello", "no reminder is inserted");
}

/// A system turn carrying block-array content relocates block-by-block,
/// through the same text-block rule the `system` field uses, into the user
/// message beside it.
#[test]
fn relocate_captures_block_array_content_of_a_messages_system_turn() {
    // Arrange
    let mut body = json!({
        "messages": [
            {"role": "user", "content": [{"type": "text", "text": "hi"}]},
            {"role": "system", "content": [
                {"type": "text", "text": "first directive"},
                {"type": "text", "text": "second directive"},
            ]},
        ]
    });

    // Act
    let _ = relocate_client_system(&mut body, false).expect("relocates");

    // Assert
    let msgs = body["messages"].as_array().expect("messages array");
    assert_eq!(msgs.len(), 1, "got: {body}");
    assert_eq!(msgs[0]["content"][0]["text"], "hi");
    assert_eq!(
        msgs[0]["content"][1]["text"],
        reminder_text("first directive\n\nsecond directive")
    );
}

#[test]
fn relocate_preserves_cache_control_on_reminder_block() {
    // Arrange: a client system block carrying a cache_control breakpoint.
    let mut body = json!({
        "system": [
            {"type": "text", "text": "cached prompt", "cache_control": {"type": "ephemeral"}},
        ],
        "messages": [{"role": "user", "content": [{"type": "text", "text": "hi"}]}]
    });

    // Act
    let _ = relocate_client_system(&mut body, false).expect("relocates");

    // Assert: the relocated reminder carries the cache_control.
    let reminder = &body["messages"][0]["content"][0];
    assert_eq!(reminder["cache_control"]["type"], "ephemeral");
}

#[test]
fn relocate_prepends_a_synthetic_user_turn_to_assistant_only_history() {
    // Arrange: only an assistant message -- no user turn to relocate into.
    let mut body = json!({
        "system": "client system prompt",
        "messages": [{"role": "assistant", "content": "prior"}]
    });

    // Act
    let _ = relocate_client_system(&mut body, false).expect("relocates");

    // Assert: identity-only system; one synthetic user turn leads the
    // history carrying only the reminder; the assistant turn follows intact.
    let sys = body["system"].as_array().expect("system is array");
    assert_eq!(sys.len(), 1);
    assert_eq!(sys[0]["text"], INTERACTIVE_IDENTITY_LINE);
    assert_eq!(
        body["messages"],
        json!([
            {"role": "user", "content": [{"type": "text", "text": reminder_text("client system prompt")}]},
            {"role": "assistant", "content": "prior"},
        ])
    );
}

#[test]
fn relocate_refuses_an_empty_conversation_and_leaves_the_body_untouched() {
    // Arrange: empty messages array.
    let mut body = json!({
        "system": "client system prompt",
        "messages": []
    });
    let before = body.clone();

    // Act
    let refusal = relocate_client_system(&mut body, false).expect_err("nowhere to land");

    // Assert
    assert!(refusal.detail.contains("no conversation"), "{refusal:?}");
    assert_eq!(body, before, "a refused relocation must not touch the body");
}

#[test]
fn relocate_identity_only_system_leaves_messages_untouched() {
    // Arrange: client system is already exactly the identity line.
    let mut body = json!({
        "system": INTERACTIVE_IDENTITY_LINE,
        "messages": [{"role": "user", "content": "hello"}]
    });

    // Act
    let _ = relocate_client_system(&mut body, false).expect("relocates");

    // Assert: identity-only system; no reminder added; message intact.
    let sys = body["system"].as_array().expect("system is array");
    assert_eq!(sys.len(), 1);
    assert_eq!(sys[0]["text"], INTERACTIVE_IDENTITY_LINE);
    assert_eq!(body["messages"][0]["content"], "hello");
}

/// The order of the list decides nothing: no text starts with two lines.
#[test]
fn no_known_identity_line_starts_with_another() {
    for (i, line) in RECOGNIZED_IDENTITY_LINES.iter().enumerate() {
        for (j, other) in RECOGNIZED_IDENTITY_LINES.iter().enumerate() {
            assert!(i == j || !line.starts_with(other), "{line} / {other}");
        }
    }
}

#[test]
fn relocate_excludes_every_known_identity_line_from_the_reminder() {
    for line in RECOGNIZED_IDENTITY_LINES {
        let mut body = json!({
            "system": [
                {"type": "text", "text": line},
                {"type": "text", "text": "rules"},
            ],
            "messages": [{"role": "user", "content": "hello"}]
        });

        let _ = relocate_client_system(&mut body, false).expect("relocates");

        assert_eq!(
            body["system"],
            json!([{"type": "text", "text": INTERACTIVE_IDENTITY_LINE}]),
            "{line}"
        );
        assert_eq!(
            body["messages"][0]["content"][0]["text"],
            format!("{SYSTEM_REMINDER_OPEN}\nrules\n{SYSTEM_REMINDER_CLOSE}"),
            "{line}"
        );
    }
}

/// A block that goes on after the line holds client text, so the relocation
/// keeps it whole.
#[test]
fn relocate_keeps_a_block_that_goes_on_after_the_line() {
    let text = format!("{INTERACTIVE_IDENTITY_LINE}\nrules");
    let mut body = json!({
        "system": [{"type": "text", "text": text}],
        "messages": [{"role": "user", "content": "hello"}]
    });

    let _ = relocate_client_system(&mut body, false).expect("relocates");

    assert_eq!(
        body["messages"][0]["content"][0]["text"],
        format!("{SYSTEM_REMINDER_OPEN}\n{text}\n{SYSTEM_REMINDER_CLOSE}")
    );
}

#[test]
fn relocate_excludes_identity_line_from_reminder() {
    // Arrange: client system = [identity line, real body].
    let mut body = json!({
        "system": [
            {"type": "text", "text": INTERACTIVE_IDENTITY_LINE},
            {"type": "text", "text": "real body"},
        ],
        "messages": [{"role": "user", "content": [{"type": "text", "text": "hi"}]}]
    });

    // Act
    let _ = relocate_client_system(&mut body, false).expect("relocates");

    // Assert: identity-only system; only the real body relocated (the
    // identity line is not duplicated into the reminder).
    let sys = body["system"].as_array().expect("system is array");
    assert_eq!(sys.len(), 1);
    assert_eq!(sys[0]["text"], INTERACTIVE_IDENTITY_LINE);
    let reminder = &body["messages"][0]["content"][0];
    assert_eq!(reminder["text"], reminder_text("real body"));
}

#[test]
fn relocated_identity_carries_no_cache_control() {
    // Arrange: a plain client system, no cache_control.
    let mut body = json!({
        "system": [{"type": "text", "text": "custom"}],
        "messages": [{"role": "user", "content": "hi"}]
    });

    // Act
    let _ = relocate_client_system(&mut body, false).expect("relocates");

    // Assert: the injected identity block has no cache breakpoint.
    let injected = &body["system"][0];
    assert!(
        injected.get("cache_control").is_none(),
        "injected identity must not add a cache breakpoint"
    );
}

#[test]
fn relocate_non_object_body_is_noop() {
    // Arrange: a body that is not a JSON object at the root.
    let mut body = Value::String("not an object".into());
    let before = body.clone();

    // Act
    let _ = relocate_client_system(&mut body, false).expect("relocates");

    // Assert: the whole transform is a no-op -- no panic, no reminder
    // insertion, no system rewrite. The body stays the same String.
    assert_eq!(body, before);
}

#[test]
fn relocate_carries_an_image_system_block_after_the_reminder() {
    // Arrange: a system array with one text block and one image block.
    let mut body = json!({
        "system": [
            {"type": "text", "text": "real body"},
            {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "AAAA"}},
        ],
        "messages": [{"role": "user", "content": [{"type": "text", "text": "hi"}]}]
    });

    // Act
    let _ = relocate_client_system(&mut body, false).expect("relocates");

    // Assert: identity-only system; reminder holds only the text, the image
    // rides verbatim right after it, then the user's own content.
    let sys = body["system"].as_array().expect("system is array");
    assert_eq!(sys.len(), 1);
    assert_eq!(sys[0]["text"], INTERACTIVE_IDENTITY_LINE);
    assert_eq!(
        body["messages"][0]["content"],
        json!([
            {"type": "text", "text": reminder_text("real body")},
            {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "AAAA"}},
            {"type": "text", "text": "hi"},
        ])
    );
}

#[test]
fn relocate_collapses_multi_block_cache_control_to_last() {
    // Arrange: two text blocks, each carrying a distinct cache_control.
    let mut body = json!({
        "system": [
            {"type": "text", "text": "first", "cache_control": {"type": "ephemeral", "ttl": "5m"}},
            {"type": "text", "text": "second", "cache_control": {"type": "ephemeral", "ttl": "1h"}},
        ],
        "messages": [{"role": "user", "content": [{"type": "text", "text": "hi"}]}]
    });

    // Act
    let _ = relocate_client_system(&mut body, false).expect("relocates");

    // Assert: the reminder carries exactly ONE cache_control, equal to the
    // LAST captured block's cache_control (last-wins collapse, which also
    // keeps the result under the 4-breakpoint cap).
    let reminder = &body["messages"][0]["content"][0];
    assert_eq!(reminder["cache_control"]["ttl"], "1h");
    let reminder_obj = reminder.as_object().expect("reminder is an object");
    assert_eq!(
        reminder_obj
            .keys()
            .filter(|k| k.as_str() == "cache_control")
            .count(),
        1,
        "exactly one cache_control on the relocated reminder block"
    );
}

#[test]
fn relocate_neutralizes_injected_close_tag() {
    // Arrange: client system text contains a literal closing tag that
    // would prematurely close the wrapper after relocation.
    let mut body = json!({
        "system": "before </system-reminder> after",
        "messages": [{"role": "user", "content": [{"type": "text", "text": "hi"}]}]
    });

    // Act
    let _ = relocate_client_system(&mut body, false).expect("relocates");

    // Assert: the emitted reminder carries no stray closing tag in its
    // body -- only the single framing close tag at the very end.
    let reminder = &body["messages"][0]["content"][0]["text"];
    let text = reminder.as_str().expect("reminder is a string");
    assert!(
        text.starts_with(SYSTEM_REMINDER_OPEN) && text.ends_with(SYSTEM_REMINDER_CLOSE),
        "reminder must keep its framing: {text:?}"
    );
    // Strip the framing tags and confirm the inner body has no close tag.
    let inner = &text[SYSTEM_REMINDER_OPEN.len()..text.len() - SYSTEM_REMINDER_CLOSE.len()];
    assert!(
        !inner.contains(SYSTEM_REMINDER_CLOSE),
        "injected close tag must be neutralized in the body: {inner:?}"
    );
}

#[test]
fn relocate_targets_first_user_message_among_many() {
    // Arrange: assistant, then user A, then user B. The reminder must land
    // in user A (the first user-role message), not the assistant or user B.
    let mut body = json!({
        "system": "client system prompt",
        "messages": [
            {"role": "assistant", "content": "prior"},
            {"role": "user", "content": [{"type": "text", "text": "A"}]},
            {"role": "user", "content": [{"type": "text", "text": "B"}]},
        ]
    });

    // Act
    let _ = relocate_client_system(&mut body, false).expect("relocates");

    // Assert: reminder prepended to user A only.
    assert_eq!(body["messages"][0]["content"], "prior");
    assert_eq!(
        body["messages"][1]["content"][0]["text"],
        reminder_text("client system prompt")
    );
    assert_eq!(body["messages"][1]["content"][1]["text"], "A");
    assert_eq!(body["messages"][2]["content"][0]["text"], "B");
}

#[test]
fn relocate_handles_absent_or_null_user_content() {
    // Arrange (a): a user message whose content key is absent.
    let mut absent = json!({
        "system": "client system prompt",
        "messages": [{"role": "user"}]
    });

    // Act
    let _ = relocate_client_system(&mut absent, false).expect("relocates");

    // Assert: content becomes an array holding only the reminder.
    let content = absent["messages"][0]["content"]
        .as_array()
        .expect("content set to array");
    assert_eq!(content.len(), 1);
    assert_eq!(content[0]["text"], reminder_text("client system prompt"));

    // Arrange (b): a user message whose content is explicitly null.
    let mut null_content = json!({
        "system": "client system prompt",
        "messages": [{"role": "user", "content": Value::Null}]
    });

    // Act
    let _ = relocate_client_system(&mut null_content, false).expect("relocates");

    // Assert: same -- content becomes an array holding only the reminder.
    let content = null_content["messages"][0]["content"]
        .as_array()
        .expect("content set to array");
    assert_eq!(content.len(), 1);
    assert_eq!(content[0]["text"], reminder_text("client system prompt"));
}

#[test]
fn relocate_handles_whitespace_only_system() {
    // Arrange: system is a whitespace-only string.
    let mut body = json!({
        "system": "   ",
        "messages": [{"role": "user", "content": "hello"}]
    });

    // Act
    let _ = relocate_client_system(&mut body, false).expect("relocates");

    // Assert: system is reduced to identity-only (sensible, no panic).
    let sys = body["system"].as_array().expect("system is array");
    assert_eq!(sys.len(), 1);
    assert_eq!(sys[0]["text"], INTERACTIVE_IDENTITY_LINE);
    // Current behavior pinned: whitespace is not a recognized identity
    // line, so it IS relocated -- the reminder wraps the whitespace.
    let content = body["messages"][0]["content"]
        .as_array()
        .expect("content promoted to array");
    assert_eq!(content[0]["text"], reminder_text("   "));
    assert_eq!(content[1]["text"], "hello");
}

// -- metadata mint -----------------------------------------------------

#[test]
fn metadata_user_id_minted_when_absent() {
    // Arrange
    let id = identity();
    let mut body = json!({"model": "claude"});

    // Act
    mint_metadata_user_id(&mut body, &id);

    // Assert
    let user_id = body["metadata"]["user_id"]
        .as_str()
        .expect("user_id is a string");
    let parsed: Value = serde_json::from_str(user_id).expect("user_id parses as JSON");
    assert_eq!(parsed["device_id"], id.device_id);
    assert_eq!(parsed["account_uuid"], id.account_uuid);
    assert_eq!(parsed["session_id"], id.session_id);
    // device_id is 64 hex chars.
    let device = parsed["device_id"].as_str().unwrap();
    assert_eq!(device.len(), 64);
    assert!(device.chars().all(|c| c.is_ascii_hexdigit()));
}

#[test]
fn metadata_user_id_key_order_is_corpus_shape() {
    // Arrange
    let id = identity();
    let mut body = json!({});

    // Act
    mint_metadata_user_id(&mut body, &id);

    // Assert: keys appear in device_id, account_uuid, session_id order.
    let user_id = body["metadata"]["user_id"].as_str().unwrap();
    let dev = user_id.find("device_id").unwrap();
    let acct = user_id.find("account_uuid").unwrap();
    let sess = user_id.find("session_id").unwrap();
    assert!(
        dev < acct && acct < sess,
        "key order must match corpus: {user_id}"
    );
}

#[test]
fn metadata_user_id_present_non_empty_untouched() {
    // Arrange
    let id = identity();
    let mut body = json!({"metadata": {"user_id": "client-supplied"}});

    // Act
    mint_metadata_user_id(&mut body, &id);

    // Assert
    assert_eq!(body["metadata"]["user_id"], "client-supplied");
}

#[test]
fn metadata_user_id_present_empty_is_minted() {
    // Arrange
    let id = identity();
    let mut body = json!({"metadata": {"user_id": ""}});

    // Act
    mint_metadata_user_id(&mut body, &id);

    // Assert
    assert_ne!(body["metadata"]["user_id"], "");
    let user_id = body["metadata"]["user_id"].as_str().unwrap();
    assert!(user_id.contains(&id.session_id));
}

#[test]
fn metadata_mint_preserves_other_metadata_keys() {
    // Arrange
    let id = identity();
    let mut body = json!({"metadata": {"other": "keep-me"}});

    // Act
    mint_metadata_user_id(&mut body, &id);

    // Assert
    assert_eq!(body["metadata"]["other"], "keep-me");
    assert!(body["metadata"]["user_id"].is_string());
}

// -- full cloak orchestration ------------------------------------------

#[test]
fn cloak_non_cc_strips_billing_stamps_identity_and_metadata() {
    // Arrange: non-CC body with billing + custom system and a user
    // message to relocate the client system into.
    let id = identity();
    let req = ChatRequest::default();
    let mut body = json!({
        "system": [
            {"type": "text", "text": "x-anthropic-billing-header: v=1"},
            {"type": "text", "text": "custom"},
        ],
        "messages": [{"role": "user", "content": "hello"}]
    });

    // Act
    cloak_oauth_egress(&mut body, &req, &id, true, &CloakConfig::default(), None)
        .expect("cloak applies");

    // Assert: billing gone, system is identity-only, the client system is
    // relocated into the first user message, metadata minted.
    let arr = body["system"].as_array().unwrap();
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["text"], INTERACTIVE_IDENTITY_LINE);
    assert!(!arr.iter().any(|b| {
        b["text"]
            .as_str()
            .is_some_and(|t| t.starts_with(BILLING_PREFIX))
    }));
    let reminder = &body["messages"][0]["content"][0];
    assert_eq!(
        reminder["text"],
        format!("{SYSTEM_REMINDER_OPEN}\ncustom\n{SYSTEM_REMINDER_CLOSE}")
    );
    assert!(body["metadata"]["user_id"].is_string());
}

#[test]
fn cloak_genuine_cc_strips_billing_and_adds_only_the_missing_line() {
    // Arrange: genuine CC (is_non_cc = false). Billing must still be
    // stripped and the missing line added, but no metadata, no reminder.
    let id = identity();
    let req = ChatRequest::default();
    let mut body = json!({
        "system": [
            {"type": "text", "text": "x-anthropic-billing-header: v=1"},
            {"type": "text", "text": "custom"},
        ],
        "messages": [{"role": "user", "content": "hello"}]
    });

    // Act
    cloak_oauth_egress(&mut body, &req, &id, false, &CloakConfig::default(), None)
        .expect("cloak applies");

    // Assert: billing stripped, the line ahead of the client's block,
    // metadata absent, and NO reminder anywhere.
    assert_eq!(
        body["system"],
        json!([
            {"type": "text", "text": INTERACTIVE_IDENTITY_LINE},
            {"type": "text", "text": "custom"},
        ])
    );
    assert!(body.get("metadata").is_none());
    assert_eq!(body["messages"][0]["content"], "hello");
    let serialized = serde_json::to_string(&body).unwrap();
    assert!(
        !serialized.contains(SYSTEM_REMINDER_OPEN),
        "genuine CC must not gain a system-reminder block"
    );
}

/// The CC lane is untouched by the messages[] capture: with `is_non_cc`
/// false no relocation runs, so a forwarded system turn reaches the wire
/// exactly as assembled.
#[test]
fn cloak_genuine_cc_leaves_a_messages_system_turn_in_place() {
    // Arrange
    let id = identity();
    let req = ChatRequest::default();
    let mut body = json!({
        "system": "you are helpful",
        "messages": [
            {"role": "user", "content": "hello"},
            {"role": "system", "content": "mid-conversation directive"},
        ]
    });

    // Act
    cloak_oauth_egress(&mut body, &req, &id, false, &CloakConfig::default(), None)
        .expect("cloak applies");

    // Assert
    let msgs = body["messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 2, "got: {body}");
    assert_eq!(msgs[1]["role"], "system");
    assert_eq!(msgs[1]["content"], "mid-conversation directive");
}

#[test]
fn mint_session_id_prefers_credential_value() {
    let id = ClaudeCodeIdentity::mint(Some("cred-session"));
    assert_eq!(id.session_id, "cred-session");
}

#[test]
fn mint_session_id_falls_back_to_fresh_uuid() {
    let id = ClaudeCodeIdentity::mint(None);
    assert!(
        uuid::Uuid::parse_str(&id.session_id).is_ok(),
        "minted session id must be a valid uuid; got {}",
        id.session_id
    );
}

#[test]
fn mint_device_id_is_64_lowercase_hex() {
    let id = ClaudeCodeIdentity::mint(None);
    assert_eq!(id.device_id.len(), 64);
    assert!(
        id.device_id
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    );
}

#[test]
fn mint_account_uuid_is_dashed_uuid() {
    let id = ClaudeCodeIdentity::mint(None);
    assert!(
        uuid::Uuid::parse_str(&id.account_uuid).is_ok(),
        "account_uuid must be a valid dashed uuid; got {}",
        id.account_uuid
    );
    assert!(id.account_uuid.contains('-'));
}

// -- tool-name normalization to mcp__ (forward) ------------------------

#[test]
fn doubles_single_underscore_mcp_prefix_only() {
    // Arrange: internal separators must be untouched.
    let mut body = json!({
        "tools": [{"name": "mcp_linear_get_issue"}]
    });

    // Act
    let reverse = normalize_tool_names_to_mcp(&mut body);

    // Assert: prefix doubled, internal underscores preserved.
    assert_eq!(body["tools"][0]["name"], "mcp__linear_get_issue");
    assert_eq!(
        reverse.get("mcp__linear_get_issue").map(String::as_str),
        Some("mcp_linear_get_issue")
    );
}

#[test]
fn renames_across_tool_choice() {
    // Arrange
    let mut body = json!({
        "tool_choice": {"type": "tool", "name": "mcp_foo"}
    });

    // Act
    let reverse = normalize_tool_names_to_mcp(&mut body);

    // Assert
    assert_eq!(body["tool_choice"]["name"], "mcp__foo");
    assert_eq!(reverse.get("mcp__foo").map(String::as_str), Some("mcp_foo"));
}

#[test]
fn tool_choice_auto_is_untouched() {
    // Arrange: tool_choice without type=="tool" has no name to rename.
    let mut body = json!({"tool_choice": {"type": "auto"}});
    let before = body.clone();

    // Act
    let reverse = normalize_tool_names_to_mcp(&mut body);

    // Assert
    assert_eq!(body, before);
    assert!(reverse.is_empty());
}

#[test]
fn renames_tool_use_in_message_history() {
    // Arrange
    let mut body = json!({
        "messages": [{
            "role": "assistant",
            "content": [{"type": "tool_use", "id": "t1", "name": "mcp_foo", "input": {}}]
        }]
    });

    // Act
    let reverse = normalize_tool_names_to_mcp(&mut body);

    // Assert
    assert_eq!(body["messages"][0]["content"][0]["name"], "mcp__foo");
    assert_eq!(reverse.get("mcp__foo").map(String::as_str), Some("mcp_foo"));
}

#[test]
fn renames_tool_reference_in_message_history() {
    // Arrange
    let mut body = json!({
        "messages": [{
            "role": "user",
            "content": [{"type": "tool_reference", "tool_name": "mcp_foo"}]
        }]
    });

    // Act
    let reverse = normalize_tool_names_to_mcp(&mut body);

    // Assert
    assert_eq!(body["messages"][0]["content"][0]["tool_name"], "mcp__foo");
    assert_eq!(reverse.get("mcp__foo").map(String::as_str), Some("mcp_foo"));
}

#[test]
fn renames_nested_tool_reference_inside_tool_result() {
    // Arrange
    let mut body = json!({
        "messages": [{
            "role": "user",
            "content": [{
                "type": "tool_result",
                "tool_use_id": "t1",
                "content": [{"type": "tool_reference", "tool_name": "mcp_foo"}]
            }]
        }]
    });

    // Act
    let reverse = normalize_tool_names_to_mcp(&mut body);

    // Assert
    assert_eq!(
        body["messages"][0]["content"][0]["content"][0]["tool_name"],
        "mcp__foo"
    );
    assert_eq!(reverse.get("mcp__foo").map(String::as_str), Some("mcp_foo"));
}

#[test]
fn idempotent_double_underscore_untouched_no_reverse_entry() {
    // Arrange: an already-mcp__ name records nothing and is unchanged.
    let mut body = json!({"tools": [{"name": "mcp__foo"}]});
    let before = body.clone();

    // Act
    let reverse = normalize_tool_names_to_mcp(&mut body);

    // Assert
    assert_eq!(body, before);
    assert!(
        reverse.is_empty(),
        "an already-normalized name must record no reverse entry"
    );
}

#[test]
fn idempotent_applying_twice_is_byte_identical() {
    // Arrange
    let mut body = json!({"tools": [{"name": "mcp_foo"}]});

    // Act: first pass renames, second is a no-op.
    normalize_tool_names_to_mcp(&mut body);
    let once = body.clone();
    let reverse2 = normalize_tool_names_to_mcp(&mut body);

    // Assert
    assert_eq!(body, once);
    assert!(reverse2.is_empty());
}

#[test]
fn builtin_tool_with_type_is_skipped() {
    // Arrange: a native builtin (non-empty "type") is left unchanged
    // even if its name happens to carry the mcp_ prefix.
    let mut body = json!({
        "tools": [{"type": "web_search_20250305", "name": "mcp_should_not_rename"}]
    });
    let before = body.clone();

    // Act
    let reverse = normalize_tool_names_to_mcp(&mut body);

    // Assert
    assert_eq!(body, before);
    assert!(reverse.is_empty());
}

#[test]
fn bare_name_is_prefixed_with_mcp_double() {
    // Arrange: a bare snake_case tool name (the hermes-style set).
    let mut body = json!({"tools": [{"name": "read_file"}]});

    // Act
    let reverse = normalize_tool_names_to_mcp(&mut body);

    // Assert: prefixed, reverse restores the bare original.
    assert_eq!(body["tools"][0]["name"], "mcp__read_file");
    assert_eq!(
        reverse.get("mcp__read_file").map(String::as_str),
        Some("read_file")
    );
}

#[test]
fn titlecase_bare_name_is_prefixed_with_mcp_double() {
    // Arrange: the bare path applies to anything non-mcp__, including
    // TitleCase names like Bash.
    let mut body = json!({"tools": [{"name": "Bash"}]});

    // Act
    let reverse = normalize_tool_names_to_mcp(&mut body);

    // Assert
    assert_eq!(body["tools"][0]["name"], "mcp__Bash");
    assert_eq!(reverse.get("mcp__Bash").map(String::as_str), Some("Bash"));
}

#[test]
fn every_non_mcp_double_name_is_cloaked_across_all_surfaces() {
    // Arrange: a mixed set of bare, TitleCase, single-mcp_, and
    // already-mcp__ names spread across every renamed surface.
    let mut body = json!({
        "tools": [{"name": "Bash"}, {"name": "glob"}, {"name": "read_file"}],
        "tool_choice": {"type": "tool", "name": "Bash"},
        "messages": [{
            "role": "assistant",
            "content": [{"type": "tool_use", "id": "t1", "name": "terminal", "input": {}}]
        }]
    });

    // Act
    let reverse = normalize_tool_names_to_mcp(&mut body);

    // Assert: every bare name became mcp__-prefixed on every surface.
    assert_eq!(body["tools"][0]["name"], "mcp__Bash");
    assert_eq!(body["tools"][1]["name"], "mcp__glob");
    assert_eq!(body["tools"][2]["name"], "mcp__read_file");
    assert_eq!(body["tool_choice"]["name"], "mcp__Bash");
    assert_eq!(body["messages"][0]["content"][0]["name"], "mcp__terminal");
    // Reverse map has one entry per distinct renamed name.
    assert_eq!(reverse.get("mcp__Bash").map(String::as_str), Some("Bash"));
    assert_eq!(reverse.get("mcp__glob").map(String::as_str), Some("glob"));
    assert_eq!(
        reverse.get("mcp__read_file").map(String::as_str),
        Some("read_file")
    );
    assert_eq!(
        reverse.get("mcp__terminal").map(String::as_str),
        Some("terminal")
    );
}

#[test]
fn full_hermes_tool_set_round_trips() {
    // Arrange: a representative subset of the real hermes tool set (all
    // bare snake_case), the empirical trigger for the billing 400.
    let names = [
        "browser_back",
        "read_file",
        "terminal",
        "write_file",
        "list_dir",
        "search",
    ];
    let tools: Vec<Value> = names.iter().map(|n| json!({"name": n})).collect();
    let mut body = json!({"tools": tools});

    // Act
    let reverse = normalize_tool_names_to_mcp(&mut body);

    // Assert: every tool is now mcp__-prefixed, one reverse entry each,
    // and the reverse fully restores the originals.
    let out = body["tools"].as_array().unwrap();
    assert_eq!(out.len(), names.len());
    for (i, n) in names.iter().enumerate() {
        let renamed = format!("mcp__{n}");
        assert_eq!(out[i]["name"], renamed);
        assert_eq!(reverse.get(&renamed).map(String::as_str), Some(*n));
    }
    assert_eq!(reverse.len(), names.len());
}

#[test]
fn cloak_oauth_egress_returns_reverse_map() {
    // Arrange
    let id = identity();
    let req = ChatRequest::default();
    let mut body = json!({"tools": [{"name": "mcp_foo"}]});

    // Act
    let result = cloak_oauth_egress(&mut body, &req, &id, true, &CloakConfig::default(), None)
        .expect("cloak applies");

    // Assert
    assert_eq!(body["tools"][0]["name"], "mcp__foo");
    assert_eq!(
        result.tool_reverse.get("mcp__foo").map(String::as_str),
        Some("mcp_foo")
    );
}

#[test]
fn normalize_is_deterministic_same_input_byte_identical() {
    // Arrange: a body exercising every renamed surface.
    let template = json!({
        "tools": [{"name": "mcp_foo"}, {"name": "Bash"}],
        "tool_choice": {"type": "tool", "name": "mcp_bar"},
        "messages": [{
            "role": "assistant",
            "content": [
                {"type": "tool_use", "id": "t1", "name": "mcp_baz", "input": {}},
                {"type": "tool_result", "tool_use_id": "t1", "content": [
                    {"type": "tool_reference", "tool_name": "mcp_qux"}
                ]}
            ]
        }]
    });

    // Act: normalize two independent clones.
    let mut a = template.clone();
    let mut b = template;
    normalize_tool_names_to_mcp(&mut a);
    normalize_tool_names_to_mcp(&mut b);

    // Assert: byte-identical serialized output.
    assert_eq!(
        serde_json::to_string(&a).unwrap(),
        serde_json::to_string(&b).unwrap()
    );
}

// -- CloakConfig defaults ----------------------------------------------

#[test]
fn cloak_config_default_is_auto_and_not_strict() {
    // Arrange / Act
    let cfg = CloakConfig::default();

    // Assert
    assert_eq!(cfg.mode, CloakMode::Auto);
    assert!(!cfg.strict_mode);
}

#[test]
fn cloak_mode_default_is_auto() {
    assert_eq!(CloakMode::default(), CloakMode::Auto);
}

// -- regression guard: default config == base cloak transforms ---------

/// With a DEFAULT (empty) CloakConfig, the non-CC post-cloak body must be
/// byte-identical to the base cloak transforms: billing strip, system
/// relocation (identity-only system + client body moved to the first user
/// message), metadata mint, and the broadened tool-name normalization.
/// This is the hard regression guard for the opt-in surface; the base is
/// the NEW relocate behavior, not the old keep-behind-identity.
#[test]
fn default_config_byte_identical_to_base_transforms() {
    // Arrange: a body exercising billing strip + system relocation +
    // tool-name normalization (mcp_ subcase AND a bare name). A user
    // message is present so the client system has somewhere to relocate.
    let id = identity();
    let req = ChatRequest::default();
    let template = json!({
        "system": [
            {"type": "text", "text": "x-anthropic-billing-header: v=1"},
            {"type": "text", "text": "custom system prompt"},
        ],
        "tools": [{"name": "mcp_linear_get_issue"}, {"name": "Bash"}],
        "messages": [{
            "role": "user",
            "content": [{"type": "text", "text": "hello"}]
        }]
    });

    // Act: one body through the cloak with a default config; a second
    // body through the SAME base transforms applied directly (strip +
    // relocate + metadata + tool-name normalization).
    let mut via_config = template.clone();
    cloak_oauth_egress(
        &mut via_config,
        &req,
        &id,
        true,
        &CloakConfig::default(),
        None,
    )
    .expect("cloak applies");

    let mut via_base = template;
    strip_billing_block(&mut via_base);
    let _ = relocate_client_system(&mut via_base, false).expect("relocates");
    mint_metadata_user_id(&mut via_base, &id);
    let _ = normalize_tool_names_to_mcp(&mut via_base);
    // The default config also canonicalizes tool order on the non-CC branch;
    // the base sequence must include the same sort to stay byte-identical.
    let _ = super::tool_sort::sort_custom_tools_by_name(&mut via_base);

    // Assert: byte-identical serialized output.
    assert_eq!(
        serde_json::to_string(&via_config).unwrap(),
        serde_json::to_string(&via_base).unwrap()
    );
    // The NEW base behavior: identity-only system, client body relocated.
    assert_eq!(via_config["system"][0]["text"], INTERACTIVE_IDENTITY_LINE);
    assert_eq!(
        via_config["messages"][0]["content"][0]["text"],
        format!("{SYSTEM_REMINDER_OPEN}\ncustom system prompt\n{SYSTEM_REMINDER_CLOSE}")
    );
    // And the BROADENED normalization applied: the mcp_ subcase doubled
    // its prefix AND the bare name gained the mcp__ prefix. The tool-array
    // sort reorders them by (post-normalization) name: mcp__Bash < mcp__linear.
    assert_eq!(via_config["tools"][0]["name"], "mcp__Bash");
    assert_eq!(via_config["tools"][1]["name"], "mcp__linear_get_issue");
}

/// Companion guard for the GENUINE-CC path (is_non_cc=false): with a
/// DEFAULT config, the post-cloak body must be byte-identical to the base
/// CC sequence -- strip_billing_block + add_missing_identity_line +
/// normalize_tool_names_to_mcp ONLY, with NO metadata user_id minted.
#[test]
fn default_config_byte_identical_to_base_transforms_genuine_cc() {
    // Arrange: same representative body as the non-CC guard.
    let id = identity();
    let req = ChatRequest::default();
    let template = json!({
        "system": [
            {"type": "text", "text": "x-anthropic-billing-header: v=1"},
            {"type": "text", "text": "custom system prompt"},
        ],
        "tools": [{"name": "mcp_linear_get_issue"}, {"name": "Bash"}],
        "messages": [{
            "role": "assistant",
            "content": [{"type": "tool_use", "id": "t1", "name": "mcp_foo", "input": {}}]
        }]
    });

    // Act: default config with is_non_cc=false vs. the base CC sequence
    // (billing strip + missing line + tool-name normalize only -- no
    // relocation, no user_id mint).
    let mut via_config = template.clone();
    cloak_oauth_egress(
        &mut via_config,
        &req,
        &id,
        false,
        &CloakConfig::default(),
        None,
    )
    .expect("cloak applies");

    let mut via_base = template;
    strip_billing_block(&mut via_base);
    assert!(add_missing_identity_line(&mut via_base));
    let _ = normalize_tool_names_to_mcp(&mut via_base);

    // Assert: byte-identical serialized output.
    assert_eq!(
        serde_json::to_string(&via_config).unwrap(),
        serde_json::to_string(&via_base).unwrap()
    );
    // The broadened normalization still applies on the CC path...
    assert_eq!(via_config["tools"][0]["name"], "mcp__linear_get_issue");
    assert_eq!(via_config["tools"][1]["name"], "mcp__Bash");
    // ...the client's prompt stays in `system` after the line, and NO
    // metadata was minted.
    assert_eq!(via_config["system"][1]["text"], "custom system prompt");
    assert!(via_config.get("metadata").is_none());
}

// -- tool-array canonicalization (normalize_tools) ---------------------

fn tool_names(body: &serde_json::Value) -> Vec<String> {
    body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn non_cc_default_sorts_tools_by_name() {
    // Fire lane: non-CC + default config (normalize_tools on) + all unique
    // named custom tools -> stable sort by post-normalization name.
    let id = identity();
    let req = ChatRequest::default();
    let mut body = json!({
        "tools": [{"name": "zebra"}, {"name": "alpha"}, {"name": "mango"}]
    });
    cloak_oauth_egress(&mut body, &req, &id, true, &CloakConfig::default(), None)
        .expect("cloak applies");
    assert_eq!(
        tool_names(&body),
        vec!["mcp__alpha", "mcp__mango", "mcp__zebra"]
    );
}

#[test]
fn genuine_cc_leaves_tool_order_untouched() {
    // is_non_cc = false: the sort never runs, so order is whatever the
    // tool-name normalization leaves (verbatim client order).
    let id = identity();
    let req = ChatRequest::default();
    let mut body = json!({
        "tools": [{"name": "zebra"}, {"name": "alpha"}]
    });
    cloak_oauth_egress(&mut body, &req, &id, false, &CloakConfig::default(), None)
        .expect("cloak applies");
    assert_eq!(tool_names(&body), vec!["mcp__zebra", "mcp__alpha"]);
}

#[test]
fn knob_off_leaves_tool_order_untouched() {
    // normalize_tools = false: even on the non-CC branch the sort stands down.
    let id = identity();
    let req = ChatRequest::default();
    let cfg = CloakConfig {
        normalize_tools: false,
        ..CloakConfig::default()
    };
    let mut body = json!({
        "tools": [{"name": "zebra"}, {"name": "alpha"}]
    });
    cloak_oauth_egress(&mut body, &req, &id, true, &cfg, None).expect("cloak applies");
    assert_eq!(tool_names(&body), vec!["mcp__zebra", "mcp__alpha"]);
}

#[test]
// Shares the counter group's guard because this fixture trips the tool-sort
// stand-down key while asserting something else; a guard only the asserting
// test carries excludes nothing.
fn non_cc_opaque_tool_stands_down_sort() {
    // A builtin (Other-shaped) tool present stands the whole sort down; the
    // non-builtin names still normalize but keep verbatim order.
    let id = identity();
    let req = ChatRequest::default();
    let mut body = json!({
        "tools": [
            {"name": "zebra"},
            {"type": "web_search_20250901", "name": "search"},
            {"name": "alpha"}
        ]
    });
    cloak_oauth_egress(&mut body, &req, &id, true, &CloakConfig::default(), None)
        .expect("cloak applies");
    // Builtins skip name normalization; the two customs are normalized but
    // NOT reordered (stand-down).
    assert_eq!(
        tool_names(&body),
        vec!["mcp__zebra", "search", "mcp__alpha"]
    );
}

#[test]
fn non_cc_cloak_is_idempotent_over_tool_sort() {
    // Running the full cloak twice yields the same bytes (the sort orders
    // the final wire names, so a second pass re-sorts to the same order).
    let id = identity();
    let req = ChatRequest::default();
    let template = json!({
        "tools": [{"name": "delta"}, {"name": "mcp_beta"}, {"name": "charlie"}]
    });
    let mut once = template.clone();
    cloak_oauth_egress(&mut once, &req, &id, true, &CloakConfig::default(), None)
        .expect("cloak applies");
    let mut twice = once.clone();
    cloak_oauth_egress(&mut twice, &req, &id, true, &CloakConfig::default(), None)
        .expect("cloak applies");
    assert_eq!(once, twice);
}
