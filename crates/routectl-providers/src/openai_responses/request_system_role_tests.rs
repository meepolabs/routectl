// System content reaching the Responses `instructions` string from BOTH
// canonical surfaces: the filtered top-level `system` first, then surviving
// `Role::System` message text in message order. The Claude Code
// billing/attribution block is withheld from either surface and counted once
// per request.
//
// `include!`d into `request_tests.rs`; all top-level imports live there.

const RESPONSES_FINGERPRINT: &str = "x-anthropic-billing-header: cc_version=9.9.9; cch=f1ng3r";
const RESPONSES_FINGERPRINT_TELL: &str = "f1ng3r";

fn system_text(text: &str) -> Message {
    Message {
        refusal: None,
        role: Role::System,
        content: MessageContent::Text(text.into()),
        reasoning: None,
        reasoning_details: Vec::new(),
        name: None,
        tool_call_id: None,
        tool_calls: None,
        extras: serde_json::Map::new(),
    }
}

fn system_parts(texts: &[&str]) -> Message {
    Message {
        refusal: None,
        role: Role::System,
        content: MessageContent::Parts(texts.iter().map(|t| text_part(t)).collect()),
        reasoning: None,
        reasoning_details: Vec::new(),
        name: None,
        tool_call_id: None,
        tool_calls: None,
        extras: serde_json::Map::new(),
    }
}

fn plain_system_block(text: &str) -> SystemBlock {
    SystemBlock {
        kind: "text".into(),
        text: text.into(),
        cache_control: None,
        citations: None,
        extras: serde_json::Map::new(),
    }
}

fn responses_fingerprint_strip_count() -> u64 {
    crate::translation_drop_metrics::translation_policy_action_snapshot()
        .into_iter()
        .find(|e| e.lane == "openai-responses" && e.policy_class == "client_fingerprint_stripped")
        .map_or(0, |e| e.action_count)
}

fn wire_with_strip_delta(req: &ChatRequest) -> (Value, u64) {
    let before = responses_fingerprint_strip_count();
    let v = translate_to_json(&cfg(), req);
    let after = responses_fingerprint_strip_count();
    (v, after - before)
}

/// The wire for `req`, asserting the lane ran and withheld nothing.
fn wire_without_strip(req: &ChatRequest) -> Value {
    crate::translation_drop_metrics::assert_lane_ran_uncounted(
        crate::openai_responses::LANE,
        "client_fingerprint_stripped",
        || translate_to_json(&cfg(), req),
    )
}

/// A direct library caller putting its system prompt in the messages array
/// must not lose it: with no top-level `system`, the Role::System text is the
/// whole `instructions` string.
#[test]
fn a_system_role_message_reaches_instructions_when_no_top_level_system_exists() {
    // Arrange
    let req = req_with(vec![system_text("be helpful"), user_text("hi")]);

    // Act
    let v = wire_without_strip(&req);

    // Assert
    assert_eq!(v["instructions"], json!("be helpful"));
    let rendered = v["input"].to_string();
    assert!(
        !rendered.contains("be helpful"),
        "system text rides instructions, never a duplicate input item: {rendered}"
    );
}

/// Both surfaces present: the top-level system comes first, then every
/// system-role message of the leading run in message order, joined by the
/// lane's block separator. A system-role message after a user turn is not
/// part of that run: it rides `input[]` at its position.
#[test]
fn top_level_system_precedes_the_leading_system_role_messages_in_message_order() {
    // Arrange
    let mut req = req_with(vec![
        system_text("message one"),
        system_parts(&["message two a", "message two b"]),
        user_text("hi"),
        system_text("message three"),
    ]);
    req.system = Some(SystemContent::Blocks(vec![
        plain_system_block("canonical one"),
        plain_system_block("canonical two"),
    ]));

    // Act
    let v = wire_without_strip(&req);

    // Assert
    assert_eq!(
        v["instructions"],
        json!("canonical one\n\ncanonical two\n\nmessage one\n\nmessage two a\nmessage two b"),
    );
    assert_eq!(
        v["input"],
        json!([
            {"type": "message", "role": "user",
             "content": [{"type": "input_text", "text": "hi"}]},
            {"type": "message", "role": "system",
             "content": [{"type": "input_text", "text": "message three"}]},
        ])
    );
}

/// Positive control on `req.system`: with no Role::System messages, the
/// top-level handling is byte-identical to before.
#[test]
fn a_top_level_system_alone_is_unchanged() {
    // Arrange
    let mut req = req_with(vec![user_text("hi")]);
    req.system = Some(SystemContent::Text("only canonical".into()));

    // Act
    let v = wire_without_strip(&req);

    // Assert
    assert_eq!(v["instructions"], json!("only canonical"));
}

/// A blank top-level system never suppresses legitimate message-system text.
#[test]
fn a_blank_top_level_system_does_not_suppress_system_role_messages() {
    // Arrange
    let mut req = req_with(vec![system_text("from messages"), user_text("hi")]);
    req.system = Some(SystemContent::Text("   ".into()));

    // Act
    let (v, _) = wire_with_strip_delta(&req);

    // Assert
    assert_eq!(v["instructions"], json!("from messages"));
}

/// Single-source pin for the Role::System strip site: the fingerprint rides
/// ONLY a system-role message, beside a clean top-level system.
#[test]
fn a_fingerprint_only_in_a_system_role_message_is_withheld_and_counted() {
    // Arrange
    let mut req = req_with(vec![
        system_text(RESPONSES_FINGERPRINT),
        system_text("message prompt"),
        user_text("hi"),
    ]);
    req.system = Some(SystemContent::Text("canonical prompt".into()));

    // Act
    let (v, delta) = wire_with_strip_delta(&req);

    // Assert
    let rendered = v.to_string();
    assert!(
        !rendered.contains(RESPONSES_FINGERPRINT_TELL),
        "the client fingerprint must not reach the wire: {rendered}"
    );
    assert_eq!(
        v["instructions"],
        json!("canonical prompt\n\nmessage prompt")
    );
    assert_eq!(
        delta, 1,
        "the message-surface withhold is one policy action"
    );
}

/// A fingerprint on both surfaces is one action for the request; both
/// legitimate sources survive in order.
#[test]
fn a_fingerprint_on_both_system_sources_is_withheld_and_counted_once() {
    // Arrange
    let mut req = req_with(vec![
        system_parts(&[RESPONSES_FINGERPRINT, "message prompt"]),
        user_text("hi"),
    ]);
    req.system = Some(SystemContent::Blocks(vec![
        plain_system_block(RESPONSES_FINGERPRINT),
        plain_system_block("canonical prompt"),
    ]));

    // Act
    let (v, delta) = wire_with_strip_delta(&req);

    // Assert
    assert!(!v.to_string().contains(RESPONSES_FINGERPRINT_TELL));
    assert_eq!(
        v["instructions"],
        json!("canonical prompt\n\nmessage prompt")
    );
    assert_eq!(
        delta, 1,
        "two stripping surfaces on one request are one action"
    );
}

/// A request whose top-level system IS the fingerprint still delivers its
/// legitimate message-system content: an empty top-level result never
/// suppresses the other source.
#[test]
fn an_all_fingerprint_top_level_system_still_delivers_message_system_text() {
    // Arrange
    let mut req = req_with(vec![system_text("message prompt"), user_text("hi")]);
    req.system = Some(SystemContent::Text(RESPONSES_FINGERPRINT.into()));

    // Act
    let (v, delta) = wire_with_strip_delta(&req);

    // Assert
    assert_eq!(v["instructions"], json!("message prompt"));
    assert_eq!(delta, 1);
}

/// Everything withheld: `instructions` is the empty string the lane always
/// serializes, and the request still counts.
#[test]
fn an_all_fingerprint_system_on_both_sources_empties_instructions_and_counts() {
    // Arrange
    let mut req = req_with(vec![system_text(RESPONSES_FINGERPRINT), user_text("hi")]);
    req.system = Some(SystemContent::Text(RESPONSES_FINGERPRINT.into()));

    // Act
    let (v, delta) = wire_with_strip_delta(&req);

    // Assert
    assert_eq!(v["instructions"], json!(""));
    assert!(!v.to_string().contains(RESPONSES_FINGERPRINT_TELL));
    assert_eq!(delta, 1);
}

/// A request that withholds a fingerprint and THEN fails translation still
/// counts: the flush sits outside the fallible input build.
#[test]
fn a_request_that_fails_after_the_message_strip_still_counts() {
    // Arrange -- an image_url that is not an object is a hard error in the
    // input build, which runs after the system surfaces are assembled.
    let req = req_with(vec![
        system_text(RESPONSES_FINGERPRINT),
        user_parts(vec![ContentPart::Known(KnownContentPart::ImageUrl {
            image_url: json!("not-an-object"),
            cache_control: None,
            extras: serde_json::Map::new(),
        })]),
    ]);

    // Act
    let before = responses_fingerprint_strip_count();
    let err = translate_err(&cfg(), &req);
    let after = responses_fingerprint_strip_count();

    // Assert
    assert!(err.contains("image_url"), "unexpected error: {err}");
    assert_eq!(
        after - before,
        1,
        "the withhold happened before the failure"
    );
}

/// The serialized `instructions` field of the request `translate` builds.
fn instructions_bytes(req: &ChatRequest) -> Vec<u8> {
    let built = translate(&cfg(), req).expect("translate");
    serde_json::to_vec(&built.instructions).expect("serialize")
}

/// A later system turn is not part of the system prompt, so changing it or
/// leaving it out never changes the `instructions` bytes the upstream
/// caches.
#[test]
fn a_changed_or_absent_later_system_turn_leaves_instructions_byte_identical() {
    // Arrange
    let request = |later: Option<&str>| {
        let mut req = req_with(model_switch_conversation(later));
        req.routectl_internal.responses_developer_turns = vec![0, 1];
        req
    };
    let baseline = request(Some(LATER_DEVELOPER_TEXT));
    let variants = [
        (
            "changed text",
            request(Some("<model_switch>a third model</model_switch>")),
        ),
        ("absent", request(None)),
    ];

    // Act
    let expected = instructions_bytes(&baseline);

    // Assert
    assert_eq!(
        String::from_utf8_lossy(&expected),
        "\"permissions\\n\\nenvironment\""
    );
    for (row, variant) in variants {
        assert_eq!(
            instructions_bytes(&variant),
            expected,
            "{row}: the later turn reached instructions"
        );
    }
}

/// The billing/attribution block on a later system turn is withheld from the
/// item it rides in place and counted once; `instructions` is untouched, so
/// no rewrite of it is declared.
#[test]
fn a_fingerprint_in_a_later_system_turn_is_withheld_in_place_and_counted_once() {
    let rows: [(&str, Message, Option<Value>); 2] = [
        (
            "fingerprint beside legitimate text",
            system_parts(&[RESPONSES_FINGERPRINT, "later rule"]),
            Some(json!({"type": "message", "role": "system",
                        "content": [{"type": "input_text", "text": "later rule"}]})),
        ),
        (
            "wholly the fingerprint",
            system_text(RESPONSES_FINGERPRINT),
            None,
        ),
    ];
    for (row, later, expected_item) in rows {
        // Arrange
        let req = req_with(vec![
            system_text("lead"),
            user_text("hi"),
            later,
            user_text("again"),
        ]);
        let before = responses_fingerprint_strip_count();

        // Act
        let (wire, edits) = translate_declaring(&cfg(), &req);
        let delta = responses_fingerprint_strip_count() - before;

        // Assert
        assert!(
            !wire.to_string().contains(RESPONSES_FINGERPRINT_TELL),
            "{row}: {wire}"
        );
        assert_eq!(wire["instructions"], json!("lead"), "{row}: {wire}");
        let input = wire["input"].as_array().expect("input array");
        match &expected_item {
            Some(item) => {
                assert_eq!(input.len(), 3, "{row}: {wire}");
                assert_eq!(&input[1], item, "{row}: {wire}");
            }
            None => assert_eq!(input.len(), 2, "{row}: {wire}"),
        }
        assert_eq!(delta, 1, "{row}");
        assert!(
            !edits.iter().any(|(_, path, _)| path == "/instructions"),
            "{row}: {edits:?}"
        );
    }
}

fn system_with_image(text: &str) -> Message {
    Message {
        content: MessageContent::Parts(vec![
            text_part(text),
            ContentPart::Known(KnownContentPart::ImageUrl {
                image_url: json!({"url": "https://example.com/a.png"}),
                cache_control: None,
                extras: serde_json::Map::new(),
            }),
        ]),
        ..system_text(text)
    }
}

/// A system turn carrying a non-text part has no place in `instructions`, so
/// it rides in place as a `system` message item with its image, and its text
/// is not copied into `instructions` as well.
#[test]
fn a_system_turn_with_an_image_rides_in_place_as_a_system_item() {
    let mut req = req_with(vec![
        user_text("hi"),
        system_with_image("match this"),
        user_text("again"),
    ]);
    req.system = Some(SystemContent::Text("be brief".into()));

    let wire = translate_to_json(&cfg(), &req);

    assert_eq!(wire["instructions"], json!("be brief"));
    let input = wire["input"].as_array().expect("input array");
    assert_eq!(input.len(), 3, "{wire}");
    assert_eq!(input[1]["role"], json!("system"));
    assert_eq!(
        input[1]["content"],
        json!([
            {"type": "input_text", "text": "match this"},
            {"type": "input_image", "image_url": "https://example.com/a.png"}
        ])
    );
}

/// A text-only leading system turn that carries unmodeled members stays in
/// place: it rides as one `system` item and its text is not also copied into
/// `instructions`. The carrier-free leading turn beside it is the control:
/// its text still reaches `instructions` and it emits no item.
#[test]
fn a_kept_text_only_system_turn_rides_in_place_and_not_in_instructions() {
    let mut extras = serde_json::Map::new();
    extras.insert("id".into(), json!("msg_kept"));
    let kept = Message {
        extras,
        ..system_text("kept rule")
    };
    let mut req = req_with(vec![kept, system_text("lifted rule"), user_text("hi")]);
    req.system = Some(SystemContent::Text("be brief".into()));

    let wire = translate_to_json(&cfg_api_key(), &req);

    assert_eq!(wire["instructions"], json!("be brief\n\nlifted rule"));
    let input = wire["input"].as_array().expect("input array");
    assert_eq!(input.len(), 2, "{wire}");
    assert_eq!(input[0]["role"], json!("system"));
    assert_eq!(
        input[0]["content"],
        json!([{"type": "input_text", "text": "kept rule"}])
    );
}

/// The fingerprint part of a system turn kept in place is withheld from the
/// item it rides in and counted once.
#[test]
fn a_fingerprint_part_in_a_kept_system_turn_is_withheld_and_counted_once() {
    let mut turn = system_with_image("match this");
    if let MessageContent::Parts(parts) = &mut turn.content {
        parts.insert(0, text_part(RESPONSES_FINGERPRINT));
    }
    let req = req_with(vec![user_text("hi"), turn]);

    let (wire, delta) = wire_with_strip_delta(&req);

    assert!(
        !wire.to_string().contains(RESPONSES_FINGERPRINT_TELL),
        "{wire}"
    );
    assert_eq!(wire["input"][1]["content"][0]["text"], json!("match this"));
    assert_eq!(delta, 1);
}

/// A leading system turn kept in place for its image rides `input[]`, so the
/// fingerprint withheld from it edits that item only: `instructions` carries
/// the liftable turn's text untouched and no rewrite of it is declared. The
/// withhold still counts once.
#[test]
fn a_fingerprint_in_a_kept_leading_system_turn_declares_no_instructions_rewrite() {
    // Arrange
    let mut kept = system_with_image("match this");
    if let MessageContent::Parts(parts) = &mut kept.content {
        parts.insert(0, text_part(RESPONSES_FINGERPRINT));
    }
    let req = req_with(vec![system_text("rules"), kept, user_text("hi")]);
    let before = responses_fingerprint_strip_count();

    // Act
    let (wire, edits) = translate_declaring(&cfg(), &req);
    let delta = responses_fingerprint_strip_count() - before;

    // Assert
    assert_eq!(wire["instructions"], json!("rules"), "{wire}");
    assert!(
        !wire.to_string().contains(RESPONSES_FINGERPRINT_TELL),
        "{wire}"
    );
    assert_eq!(
        wire["input"][0],
        json!({"type": "message", "role": "system", "content": [
            {"type": "input_text", "text": "match this"},
            {"type": "input_image", "image_url": "https://example.com/a.png"}
        ]}),
        "{wire}"
    );
    assert_eq!(delta, 1);
    assert!(
        !edits.iter().any(|(_, path, _)| path == "/instructions"),
        "{edits:?}"
    );
}

fn other_role_parts(tag: &str, texts: &[&str]) -> Message {
    Message {
        role: Role::Other(tag.into()),
        ..system_parts(texts)
    }
}

fn other_role_text(tag: &str, text: &str) -> Message {
    Message {
        role: Role::Other(tag.into()),
        ..system_text(text)
    }
}

/// Single-source pin for the developer-turn strip site: the fingerprint rides
/// ONLY a `developer` turn forwarded in place. The turn keeps its role, its
/// position and its other text; none of it moves into `instructions`.
#[test]
fn a_fingerprint_only_in_a_developer_turn_is_withheld_from_responses_and_counted() {
    // Arrange
    let req = req_with(vec![
        user_text("hi"),
        other_role_parts("developer", &[RESPONSES_FINGERPRINT, "dev-legit-sentinel"]),
        user_text("again"),
    ]);

    // Act
    let (wire, delta) = wire_with_strip_delta(&req);

    // Assert
    assert!(
        !wire.to_string().contains(RESPONSES_FINGERPRINT_TELL),
        "the fingerprint in a developer turn reached the wire: {wire}"
    );
    assert_eq!(wire["instructions"], json!(""));
    let input = wire["input"].as_array().expect("input array");
    assert_eq!(input.len(), 3, "{wire}");
    assert_eq!(input[1]["role"], json!("developer"));
    assert_eq!(
        input[1]["content"],
        json!([{"type": "input_text", "text": "dev-legit-sentinel"}])
    );
    assert_eq!(input[2]["content"][0]["text"], json!("again"));
    assert_eq!(delta, 1, "the developer-turn withhold is one policy action");
}

/// Per-row expectation for an `Other`-role turn between two user turns: the
/// wire `input[1]` the row must produce (or `None` when the turn leaves the
/// wire) and the policy-action delta.
#[test]
fn other_role_turns_are_screened_only_when_they_carry_system_authority() {
    let rows: Vec<(&str, Message, Option<Value>, u64)> = vec![
        (
            "developer text that is wholly the fingerprint leaves the wire",
            other_role_text("developer", RESPONSES_FINGERPRINT),
            None,
            1,
        ),
        (
            "developer without the fingerprint passes through unchanged",
            other_role_parts("developer", &["dev one", "dev two"]),
            Some(json!({"type": "message", "role": "developer", "content": [
                {"type": "input_text", "text": "dev one"},
                {"type": "input_text", "text": "dev two"}]})),
            0,
        ),
        (
            "a mid-string billing prefix in a developer turn is kept",
            other_role_text("developer", "note x-anthropic-billing-header: not leading"),
            Some(json!({"type": "message", "role": "developer", "content": [
                {"type": "input_text", "text": "note x-anthropic-billing-header: not leading"}]})),
            0,
        ),
        (
            "a non-authority tag is not screened",
            other_role_parts("moderator", &[RESPONSES_FINGERPRINT, "mod text"]),
            Some(json!({"type": "message", "role": "moderator", "content": [
                {"type": "input_text", "text": RESPONSES_FINGERPRINT},
                {"type": "input_text", "text": "mod text"}]})),
            0,
        ),
    ];
    for (name, turn, expected, expected_delta) in rows {
        // Arrange
        let req = req_with(vec![user_text("hi"), turn, user_text("again")]);

        // Act
        let (wire, delta) = wire_with_strip_delta(&req);

        // Assert
        let input = wire["input"].as_array().expect("input array");
        match &expected {
            Some(item) => {
                assert_eq!(input.len(), 3, "{name}: {wire}");
                assert_eq!(&input[1], item, "{name}");
            }
            None => {
                assert_eq!(input.len(), 2, "{name}: {wire}");
                assert_eq!(input[1]["content"][0]["text"], json!("again"), "{name}");
            }
        }
        assert_eq!(wire["instructions"], json!(""), "{name}");
        assert_eq!(delta, expected_delta, "{name}");
    }
}

/// An unmodeled part whose `type` tag routectl does not recognize but which
/// still carries a `text` field.
fn unmodeled_text_part(text: &str) -> ContentPart {
    let mut extras = serde_json::Map::new();
    extras.insert("text".into(), Value::String(text.into()));
    ContentPart::Other {
        type_tag: "Text".into(),
        cache_control: None,
        extras,
    }
}

/// The block screen is per carrier, not per modeled type: the block riding an
/// unmodeled text-bearing part of a system or developer turn kept in place is
/// counted once as withheld, and the same part without the block counts
/// nothing. The unmodeled part itself never reaches this wire (the content
/// build drops it), so the count is what tells the two apart.
#[test]
fn an_unmodeled_part_carrying_the_fingerprint_is_withheld_from_responses_and_counted() {
    let rows: [(&str, Role, &str, u64); 4] = [
        ("system turn", Role::System, RESPONSES_FINGERPRINT, 1),
        (
            "developer turn",
            Role::Other("developer".into()),
            RESPONSES_FINGERPRINT,
            1,
        ),
        (
            "system turn without the fingerprint",
            Role::System,
            "plain",
            0,
        ),
        (
            "developer turn without the fingerprint",
            Role::Other("developer".into()),
            "plain",
            0,
        ),
    ];
    for (name, role, unmodeled_text, expected_delta) in rows {
        // Arrange
        let wire_role = match &role {
            Role::Other(tag) => tag.clone(),
            _ => "system".to_string(),
        };
        let turn = Message {
            role,
            content: MessageContent::Parts(vec![
                unmodeled_text_part(unmodeled_text),
                text_part("legit-sentinel"),
            ]),
            ..system_text("")
        };
        let req = req_with(vec![user_text("hi"), turn, user_text("again")]);

        // Act
        let (wire, delta) = wire_with_strip_delta(&req);

        // Assert
        assert!(
            !wire.to_string().contains(RESPONSES_FINGERPRINT_TELL),
            "{name}: {wire}"
        );
        assert_eq!(wire["instructions"], json!(""), "{name}");
        let input = wire["input"].as_array().expect("input array");
        assert_eq!(input.len(), 3, "{name}: {wire}");
        assert_eq!(input[1]["role"], json!(wire_role), "{name}");
        assert_eq!(
            input[1]["content"],
            json!([{"type": "input_text", "text": "legit-sentinel"}]),
            "{name}"
        );
        assert_eq!(delta, expected_delta, "{name}");
    }
}

/// A document part whose `text` source carries `text` inline.
fn text_source_document_part(text: &str) -> ContentPart {
    ContentPart::Known(KnownContentPart::Document {
        source: json!({"type": "text", "media_type": "text/plain", "data": text}),
        title: None,
        citations: None,
        cache_control: None,
        extras: serde_json::Map::new(),
    })
}

/// A document whose source carries the block inline is screened like a text
/// part: withheld from a system or developer turn kept in place and counted
/// once.
#[test]
fn a_document_source_carrying_the_fingerprint_is_withheld_from_responses_and_counted() {
    let rows: [(&str, Role); 2] = [
        ("system turn", Role::System),
        ("developer turn", Role::Other("developer".into())),
    ];
    for (name, role) in rows {
        // Arrange
        let wire_role = match &role {
            Role::Other(tag) => tag.clone(),
            _ => "system".to_string(),
        };
        let turn = Message {
            role,
            content: MessageContent::Parts(vec![
                text_source_document_part(RESPONSES_FINGERPRINT),
                text_part("legit-sentinel"),
            ]),
            ..system_text("")
        };
        let req = req_with(vec![user_text("hi"), turn, user_text("again")]);

        // Act
        let (wire, delta) = wire_with_strip_delta(&req);

        // Assert
        assert!(
            !wire.to_string().contains(RESPONSES_FINGERPRINT_TELL),
            "{name}: {wire}"
        );
        let input = wire["input"].as_array().expect("input array");
        assert_eq!(input.len(), 3, "{name}: {wire}");
        assert_eq!(input[1]["role"], json!(wire_role), "{name}");
        assert_eq!(
            input[1]["content"],
            json!([{"type": "input_text", "text": "legit-sentinel"}]),
            "{name}"
        );
        assert_eq!(delta, 1, "{name}");
    }
}
