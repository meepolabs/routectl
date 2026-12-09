//! The conversation key: which request changes keep it, which give another
//! one, when there is none, and how the salt file is minted and adopted.

use std::path::Path;
use std::sync::Arc;

use routectl_core::test_utils::{assistant_text_msg, user_msg};
use routectl_core::{
    CacheControl, ChatRequest, ContentPart, CustomTool, KnownContentPart, Message, MessageContent,
    Role, SystemBlock, SystemContent, ToolDef,
};
use routectl_testkit::ScopedEnv;
use routectl_testkit::{CapturedEvent, capture_events};
use serde_json::json;

use super::{
    ConversationKeySalt, SALT_FILE, derive_conversation_key, load_conversation_key_salt,
    load_conversation_key_salt_in, load_with_writer,
};

const SALT_LEN: usize = 32;

type Change = fn(ChatRequest) -> ChatRequest;

fn salt(fill: u8) -> ConversationKeySalt {
    ConversationKeySalt([fill; SALT_LEN])
}

fn text_block(text: &str, cache_control: Option<CacheControl>) -> SystemBlock {
    SystemBlock {
        kind: "text".into(),
        text: text.into(),
        cache_control,
        citations: None,
        extras: serde_json::Map::new(),
    }
}

fn billing_block(checksum: &str) -> SystemBlock {
    text_block(
        &format!("x-anthropic-billing-header: cc_version=2.1.0; cch={checksum};"),
        None,
    )
}

fn user_parts(text: &str, cache_control: Option<CacheControl>) -> Message {
    Message {
        content: MessageContent::Parts(vec![ContentPart::Known(KnownContentPart::Text {
            text: text.into(),
            citations: None,
            cache_control,
            extras: serde_json::Map::new(),
        })]),
        ..user_msg("")
    }
}

fn tool(name: &str) -> ToolDef {
    ToolDef::Custom(CustomTool {
        name: name.into(),
        description: Some("Read a file".into()),
        input_schema: json!({"type": "object"}),
        cache_control: None,
        defer_loading: None,
        strict: None,
        type_tag: None,
        extras: serde_json::Map::new(),
    })
}

/// A Claude-Code-shaped opening turn: billing block plus prose system
/// prompt, one tool, request metadata, and one annotated user message.
fn opening() -> ChatRequest {
    ChatRequest {
        model: "claude-opus".into(),
        messages: Arc::from(vec![user_parts(
            "Summarize the repository layout.",
            Some(CacheControl::ephemeral_5m()),
        )]),
        system: Some(SystemContent::Blocks(vec![
            billing_block("00001"),
            text_block(
                "You are a careful coding agent.",
                Some(CacheControl::ephemeral_5m()),
            ),
        ])),
        tools: Some(vec![tool("read_file")]),
        max_tokens: Some(4096),
        provider_extras: Some(json!({"metadata": {"user_id": "u-1"}})),
        ..Default::default()
    }
}

fn with_messages(req: ChatRequest, messages: Vec<Message>) -> ChatRequest {
    ChatRequest {
        messages: Arc::from(messages),
        ..req
    }
}

fn key(req: &ChatRequest) -> Option<String> {
    derive_conversation_key(&salt(7), req)
}

// ------------------------------------------------------------ derivation

#[test]
fn changes_outside_the_normalized_opening_keep_the_key() {
    let later_turn = |req: ChatRequest| {
        with_messages(
            req,
            vec![
                user_parts("Summarize the repository layout.", None),
                assistant_text_msg("One crate."),
                user_parts(
                    "Now list its dependencies.",
                    Some(CacheControl::ephemeral_5m()),
                ),
            ],
        )
    };
    let rows: [(&str, Change); 12] = [
        ("cache annotation moved off the first user message", |req| {
            with_messages(
                req,
                vec![user_parts("Summarize the repository layout.", None)],
            )
        }),
        ("cache annotation added on the system block", |req| {
            ChatRequest {
                system: Some(SystemContent::Blocks(vec![
                    billing_block("00001"),
                    text_block(
                        "You are a careful coding agent.",
                        Some(CacheControl::ephemeral_1h()),
                    ),
                ])),
                ..req
            }
        }),
        ("billing block changed", |req| ChatRequest {
            system: Some(SystemContent::Blocks(vec![
                billing_block("99999"),
                text_block(
                    "You are a careful coding agent.",
                    Some(CacheControl::ephemeral_5m()),
                ),
            ])),
            ..req
        }),
        ("billing block removed", |req| ChatRequest {
            system: Some(SystemContent::Blocks(vec![text_block(
                "You are a careful coding agent.",
                Some(CacheControl::ephemeral_5m()),
            )])),
            ..req
        }),
        ("model changed", |req| ChatRequest {
            model: "claude-haiku".into(),
            ..req
        }),
        ("tools changed", |req| ChatRequest {
            tools: Some(vec![tool("read_file"), tool("write_file")]),
            ..req
        }),
        ("tool choice set", |req| ChatRequest {
            tool_choice: Some(json!({"type": "any"})),
            ..req
        }),
        ("sampling changed", |req| ChatRequest {
            temperature: Some(0.2),
            top_p: Some(0.9),
            max_tokens: Some(1024),
            stop: Some(vec!["END".into()]),
            ..req
        }),
        ("provider extras changed", |req| ChatRequest {
            provider_extras: Some(json!({
                "metadata": {"user_id": "u-2"},
                "context_management": {"edits": [{"type": "clear_thinking"}]},
            })),
            ..req
        }),
        ("user field set", |req| ChatRequest {
            user: Some("someone".into()),
            ..req
        }),
        ("one later turn appended", |req| {
            let mut messages = req.messages.to_vec();
            messages.push(assistant_text_msg("One crate."));
            messages.push(user_msg("Thanks."));
            with_messages(req, messages)
        }),
        ("later turns appended and the annotation moved", |req| {
            with_messages(
                req,
                vec![
                    user_parts("Summarize the repository layout.", None),
                    assistant_text_msg("One crate."),
                    user_parts(
                        "Now list its dependencies.",
                        Some(CacheControl::ephemeral_5m()),
                    ),
                ],
            )
        }),
    ];
    let base = key(&opening()).expect("premise: the opening has a key");
    assert_eq!(key(&later_turn(opening())).as_ref(), Some(&base), "premise");

    for (name, change) in rows {
        // Arrange
        let changed = change(opening());

        // Act
        let changed_key = key(&changed);

        // Assert
        assert_eq!(changed_key.as_ref(), Some(&base), "{name}");
    }
}

#[test]
fn a_billing_only_system_keys_like_an_absent_one() {
    // Arrange
    let absent = ChatRequest {
        system: None,
        ..opening()
    };
    let billing_only = ChatRequest {
        system: Some(SystemContent::Text(
            "x-anthropic-billing-header: cc_version=2.1.0; cch=1;".into(),
        )),
        ..opening()
    };

    // Act
    let (absent_key, billing_key) = (key(&absent), key(&billing_only));

    // Assert
    assert!(absent_key.is_some(), "premise: keyed");
    assert_eq!(billing_key, absent_key);
}

#[test]
fn a_different_opening_gives_another_key() {
    let rows: [(&str, Change); 4] = [
        ("different system text", |req| ChatRequest {
            system: Some(SystemContent::Blocks(vec![
                billing_block("00001"),
                text_block(
                    "You are a terse reviewer.",
                    Some(CacheControl::ephemeral_5m()),
                ),
            ])),
            ..req
        }),
        ("system removed", |req| ChatRequest {
            system: None,
            ..req
        }),
        ("different first user message", |req| {
            with_messages(
                req,
                vec![user_parts(
                    "Summarize the test layout.",
                    Some(CacheControl::ephemeral_5m()),
                )],
            )
        }),
        (
            "first user message after a leading assistant turn differs",
            |req| {
                with_messages(
                    req,
                    vec![
                        assistant_text_msg("Summarize the repository layout."),
                        user_parts("Hello.", None),
                    ],
                )
            },
        ),
    ];
    let base = key(&opening()).expect("premise: the opening has a key");

    for (name, change) in rows {
        // Arrange
        let changed = change(opening());

        // Act
        let changed_key = key(&changed).expect("still keyed");

        // Assert
        assert_ne!(changed_key, base, "{name}");
    }
}

#[test]
fn a_request_without_a_user_message_has_no_key() {
    let rows: [(&str, Vec<Message>); 3] = [
        ("system only", vec![]),
        ("assistant only", vec![assistant_text_msg("Hello.")]),
        (
            "system-role message only",
            vec![Message {
                role: Role::System,
                ..user_msg("Be brief.")
            }],
        ),
    ];
    let control = with_messages(opening(), vec![user_msg("Hi.")]);
    assert!(
        key(&control).is_some(),
        "control: one user message is keyed"
    );

    for (name, messages) in rows {
        // Arrange
        let req = with_messages(opening(), messages);

        // Act
        let derived = key(&req);

        // Assert
        assert_eq!(derived, None, "{name}");
    }
}

#[test]
fn a_different_salt_gives_another_key() {
    // Arrange
    let req = opening();

    // Act
    let first = derive_conversation_key(&salt(1), &req);
    let second = derive_conversation_key(&salt(2), &req);

    // Assert
    assert!(first.is_some(), "premise: keyed");
    assert_ne!(first, second);
}

#[test]
fn system_and_first_user_message_do_not_run_together() {
    // Arrange
    let split = |system: &str, user: &str| ChatRequest {
        system: Some(SystemContent::Text(system.into())),
        messages: Arc::from(vec![user_msg(user)]),
        ..Default::default()
    };

    // Act
    let left = key(&split("ab", "c"));
    let right = key(&split("a", "bc"));

    // Assert
    assert!(left.is_some(), "premise: keyed");
    assert_ne!(left, right);
}

/// The `conversation-key/v1` stream for a fixed salt and opening. Changing
/// it rotates every derived key in every ledger: bump the version instead.
#[test]
fn the_stream_for_a_fixed_salt_and_opening_is_pinned() {
    // Arrange
    let req = ChatRequest {
        system: Some(SystemContent::Text(
            "You are a careful coding agent.".into(),
        )),
        messages: Arc::from(vec![user_msg("Summarize the repository layout.")]),
        ..Default::default()
    };

    // Act
    let derived = derive_conversation_key(&salt(7), &req);

    // Assert
    assert_eq!(derived.as_deref(), Some(PINNED_KEY));
}

const PINNED_KEY: &str = "456387d93bb8d1923e4e341ff58bce4a5b3cebfc81cc82ae8a41c6fa1b0badbd";

#[test]
fn the_salt_debug_never_shows_its_bytes() {
    // Arrange
    let bytes: [u8; SALT_LEN] = std::array::from_fn(|i| 0xa0 + i as u8);
    let salt = ConversationKeySalt(bytes);
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();

    // Act
    let rendered = format!("{salt:?} {salt:#?}");

    // Assert
    assert!(rendered.contains("redacted"), "{rendered}");
    for leak in [format!("{bytes:?}"), hex, bytes[0].to_string()] {
        assert!(!rendered.contains(&leak), "{rendered} shows {leak}");
    }
}

// ------------------------------------------------------------ salt file

fn warnings(events: &[CapturedEvent]) -> Vec<&CapturedEvent> {
    events
        .iter()
        .filter(|e| e.level == tracing::Level::WARN)
        .collect()
}

fn salt_bytes(dir: &Path) -> Vec<u8> {
    std::fs::read(dir.join(SALT_FILE)).expect("salt file readable")
}

#[cfg(unix)]
fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).expect("stat").permissions().mode() & 0o777
}

#[test]
fn a_missing_salt_file_is_minted_owner_only_and_then_adopted() {
    // Arrange
    let dir = tempfile::tempdir().expect("tempdir");
    let config_dir = dir.path().join("routectl");

    // Act
    let mut minted = None;
    let events = capture_events(|| minted = load_conversation_key_salt_in(&config_dir));
    let minted = minted.expect("a missing file mints a salt");
    let adopted = load_conversation_key_salt_in(&config_dir).expect("adopted");

    // Assert
    let on_disk = salt_bytes(&config_dir);
    assert_eq!(on_disk.len(), SALT_LEN);
    assert_eq!(minted.0.as_slice(), on_disk.as_slice());
    assert_eq!(adopted.0, minted.0);
    assert_ne!(minted.0, [0; SALT_LEN], "minted from a random source");
    assert!(warnings(&events).is_empty(), "{events:#?}");
    #[cfg(unix)]
    assert_eq!(mode(&config_dir.join(SALT_FILE)), 0o600);
}

#[test]
fn a_valid_salt_file_is_adopted_unchanged() {
    // Arrange
    let dir = tempfile::tempdir().expect("tempdir");
    let stored: [u8; SALT_LEN] = std::array::from_fn(|i| i as u8);
    std::fs::write(dir.path().join(SALT_FILE), stored).expect("seed");

    // Act
    let mut adopted = None;
    let events = capture_events(|| adopted = load_conversation_key_salt_in(dir.path()));

    // Assert
    assert_eq!(adopted.expect("adopted").0, stored);
    assert_eq!(salt_bytes(dir.path()), stored);
    assert!(warnings(&events).is_empty(), "{events:#?}");
}

#[test]
fn an_invalid_salt_file_is_reminted_with_one_warning() {
    let rows: [(&str, usize); 3] = [("empty", 0), ("one short", 31), ("one long", 33)];

    for (name, len) in rows {
        // Arrange
        let dir = tempfile::tempdir().expect("tempdir");
        let stored = vec![0x5a; len];
        std::fs::write(dir.path().join(SALT_FILE), &stored).expect("seed");

        // Act
        let mut reminted = None;
        let events = capture_events(|| reminted = load_conversation_key_salt_in(dir.path()));

        // Assert
        let reminted = reminted.unwrap_or_else(|| panic!("{name}: re-minted"));
        let on_disk = salt_bytes(dir.path());
        assert_eq!(reminted.0.as_slice(), on_disk.as_slice(), "{name}");
        assert_eq!(on_disk.len(), SALT_LEN, "{name}");
        assert_eq!(warnings(&events).len(), 1, "{name}: {events:#?}");
        #[cfg(unix)]
        assert_eq!(mode(&dir.path().join(SALT_FILE)), 0o600, "{name}");
    }
}

#[test]
fn a_malformed_salt_that_cannot_be_replaced_gives_no_salt_and_one_warning() {
    // Arrange: the platform writer re-asserts the folder mode it owns, so
    // a failing replacement is only reachable through the writer itself.
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join(SALT_FILE), [0x5a; SALT_LEN - 1]).expect("seed");
    let refuse: fn(&Path, &[u8]) -> Result<(), String> = |_, _| Err("refused".into());

    // Act
    let mut loaded = Some(salt(0));
    let events = capture_events(|| loaded = load_with_writer(dir.path(), refuse));

    // Assert
    assert!(loaded.is_none());
    assert_eq!(warnings(&events).len(), 1, "{events:#?}");
    assert_eq!(salt_bytes(dir.path()).len(), SALT_LEN - 1, "left as found");
}

#[cfg(unix)]
type MakeUnusable = fn(&Path) -> std::path::PathBuf;

#[cfg(unix)]
#[test]
fn an_unusable_salt_location_gives_no_salt_and_one_warning() {
    use std::os::unix::fs::PermissionsExt;

    // Root ignores folder permissions, so the read-only row cannot fail
    // there. A folder this process creates is owned by its effective uid.
    let probe = tempfile::tempdir().expect("tempdir");
    if std::os::unix::fs::MetadataExt::uid(&std::fs::metadata(probe.path()).expect("stat")) == 0 {
        eprintln!("skipped: running as root, a read-only folder is still writable");
        return;
    }
    // The writer re-asserts 0700 on a folder it owns, so a read-only
    // folder only blocks the mint when it is the PARENT of a missing one.
    let rows: [(&str, MakeUnusable); 2] = [
        ("config folder missing under a read-only parent", |dir| {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o500)).expect("chmod");
            dir.join("routectl")
        }),
        ("salt path is a folder", |dir| {
            std::fs::create_dir(dir.join(SALT_FILE)).expect("mkdir");
            dir.to_path_buf()
        }),
    ];

    for (name, unusable) in rows {
        // Arrange
        let dir = tempfile::tempdir().expect("tempdir");
        let config_dir = unusable(dir.path());

        // Act
        let mut loaded = Some(salt(0));
        let events = capture_events(|| loaded = load_conversation_key_salt_in(&config_dir));

        // Assert
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700))
            .expect("restore for cleanup");
        assert!(loaded.is_none(), "{name}");
        assert_eq!(warnings(&events).len(), 1, "{name}: {events:#?}");
    }
}

#[test]
#[serial_test::serial]
fn the_salt_lives_in_the_routectl_config_folder() {
    // Arrange: an isolated temp dir, never the live config.
    let dir = tempfile::tempdir().expect("tempdir");
    let _xdg = ScopedEnv::set("XDG_CONFIG_HOME", dir.path());

    // Act
    let loaded = load_conversation_key_salt().expect("minted");

    // Assert
    assert_eq!(salt_bytes(&dir.path().join("routectl")), loaded.0);
}

#[test]
#[serial_test::serial]
fn no_config_folder_gives_no_salt_and_one_warning() {
    // Arrange
    let _xdg = ScopedEnv::unset("XDG_CONFIG_HOME");
    let _home = ScopedEnv::unset("HOME");

    // Act
    let mut loaded = Some(salt(0));
    let events = capture_events(|| loaded = load_conversation_key_salt());

    // Assert
    assert!(loaded.is_none());
    assert_eq!(warnings(&events).len(), 1, "{events:#?}");
}
