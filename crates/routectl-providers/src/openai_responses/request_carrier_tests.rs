// Members a client sent that this hub does not model, carried on canonical
// messages and parts, and the top-level extras outside the allowlist: what
// each auth surface emits, withholds, declares and counts.
//
// `include!`d into `request_tests.rs`; all top-level imports live there.

const CARRIER_CLASS: &str = "unknown_member_withheld";

fn members(pairs: &[(&str, Value)]) -> serde_json::Map<String, Value> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), value.clone()))
        .collect()
}

fn carried_text_part(text: &str, extras: serde_json::Map<String, Value>) -> ContentPart {
    ContentPart::Known(KnownContentPart::Text {
        text: text.into(),
        citations: None,
        cache_control: None,
        extras,
    })
}

fn with_members(message: Message, extras: serde_json::Map<String, Value>) -> Message {
    Message { extras, ..message }
}

/// A user message item with an `id` and one `input_text` part carrying a
/// member, as the Responses ingress builds it.
fn carried_user_turn() -> Message {
    with_members(
        user_parts(vec![carried_text_part(
            "hi",
            members(&[("annotations", json!(["n\u{e9}"]))]),
        )]),
        members(&[("id", json!("msg_user_1"))]),
    )
}

fn responses_request(messages: Vec<Message>) -> ChatRequest {
    let mut req = req_with(messages);
    req.routectl_internal.provenance = routectl_core::RequestProvenance::ResponsesIngress;
    req
}

/// The api-key and ChatGPT-OAuth surfaces emit a message's members on its
/// item and a part's members on its block; Bedrock Mantle emits neither.
#[test]
fn message_and_part_members_ride_the_first_party_surfaces_only() {
    let rows = [
        ("api-key", cfg_api_key(), true),
        ("chatgpt-oauth", cfg(), true),
        ("bedrock-mantle", cfg_bedrock_mantle(), false),
    ];
    for (surface, cfg, emits) in rows {
        // Arrange
        let req = responses_request(vec![carried_user_turn()]);

        // Act
        let wire = translate_to_json(&cfg, &req);

        // Assert
        let item = &wire["input"][0];
        let block = &item["content"][0];
        assert_eq!(block["text"], json!("hi"), "{surface}: {wire}");
        if emits {
            assert_eq!(item["id"], json!("msg_user_1"), "{surface}: {wire}");
            assert_eq!(
                block["annotations"],
                json!(["n\u{e9}"]),
                "{surface}: {wire}"
            );
        } else {
            assert!(item.get("id").is_none(), "{surface}: {wire}");
            assert!(block.get("annotations").is_none(), "{surface}: {wire}");
        }
    }
}

/// A request from another ingress dialect carries members spelled for that
/// dialect's wire, so none of them reaches this one.
#[test]
fn members_from_another_dialect_never_reach_the_responses_wire() {
    // Arrange
    let mut req = responses_request(vec![carried_user_turn()]);
    req.routectl_internal.provenance = routectl_core::RequestProvenance::OpenaiIngress;

    // Act
    let wire = translate_to_json(&cfg_api_key(), &req);

    // Assert
    assert_eq!(
        wire["input"][0]["content"][0]["text"],
        json!("hi"),
        "{wire}"
    );
    assert!(wire["input"][0].get("id").is_none(), "{wire}");
    assert!(
        wire["input"][0]["content"][0].get("annotations").is_none(),
        "{wire}"
    );
}

/// A carried member never replaces or recreates a member the wire node
/// writes itself, present or not: on the message item, on an `input_text`,
/// `output_text` and `input_image` block, and on a `function_call_output`.
#[test]
fn a_carried_member_naming_a_typed_member_never_reaches_the_wire() {
    let image_part = ContentPart::Known(KnownContentPart::ImageUrl {
        image_url: json!({"url": "https://example.com/a.png"}),
        cache_control: None,
        extras: members(&[("detail", json!("high")), ("type", json!("input_file"))]),
    });
    let user = with_members(
        user_parts(vec![
            carried_text_part(
                "hi",
                members(&[
                    ("type", json!("input_file")),
                    ("prompt_cache_breakpoint", json!({"mode": "explicit"})),
                    ("keep", json!(1)),
                ]),
            ),
            image_part,
        ]),
        members(&[("type", json!("reasoning")), ("id", json!("m1"))]),
    );
    let assistant = assistant_parts(vec![carried_text_part(
        "ok",
        members(&[("type", json!("input_text")), ("keep", json!(2))]),
    )]);
    let tool = with_members(
        tool_message("call_1", "42"),
        members(&[
            ("output", json!("forged")),
            ("call_id", json!("x")),
            ("id", json!("fco_1")),
        ]),
    );
    let req = responses_request(vec![user, assistant, tool]);

    // Act
    let wire = translate_to_json(&cfg_api_key(), &req);

    // Assert
    let input = &wire["input"];
    assert_eq!(input[0]["type"], json!("message"), "{wire}");
    assert_eq!(input[0]["id"], json!("m1"), "{wire}");
    assert_eq!(
        input[0]["content"][0],
        json!({"type": "input_text", "text": "hi", "keep": 1}),
        "{wire}"
    );
    assert_eq!(
        input[0]["content"][1],
        json!({"type": "input_image", "image_url": "https://example.com/a.png"}),
        "a carried `detail` must not recreate the typed member the part left absent: {wire}"
    );
    assert_eq!(
        input[1]["content"][0],
        json!({"type": "output_text", "text": "ok", "keep": 2}),
        "{wire}"
    );
    assert_eq!(
        input[2],
        json!({"type": "function_call_output", "call_id": "call_1", "output": "42", "id": "fco_1"}),
        "{wire}"
    );
}

/// A `prompt_cache_breakpoint` in a part's carrier never ships: the
/// breakpoint record alone places one, on the surface that takes it.
#[test]
fn only_the_breakpoint_record_places_a_prompt_cache_breakpoint() {
    // Arrange
    let carried = members(&[("prompt_cache_breakpoint", json!({"mode": "carried"}))]);
    let mut req = responses_request(vec![user_parts(vec![carried_text_part("hi", carried)])]);
    let recorded = recorded_breakpoint(Some(0), "hi", "/input/0/content/0");
    req.routectl_internal.responses_cache_breakpoints = vec![recorded];
    let no_record = responses_request(req.messages.to_vec());

    // Act
    let placed = translate_to_json(&cfg_api_key(), &req);
    let unplaced = translate_to_json(&cfg_api_key(), &no_record);

    // Assert
    assert_eq!(
        placed["input"][0]["content"][0]["prompt_cache_breakpoint"],
        breakpoint_value(),
        "{placed}"
    );
    assert!(
        unplaced["input"][0]["content"][0]
            .get("prompt_cache_breakpoint")
            .is_none(),
        "{unplaced}"
    );
}

/// A kept system turn rides `input[]` in place with its members, under the
/// role the client wrote: `developer` when the ingress recorded it as a
/// developer item, else `system` (on api-key; ChatGPT-OAuth refuses a
/// `system` input message). Its text is not copied into `instructions`.
#[test]
fn a_kept_system_turn_rides_in_place_with_its_members_and_its_inbound_role() {
    let kept = |id: &str, text: &str| {
        with_members(
            Message {
                role: Role::System,
                content: MessageContent::Text(text.into()),
                ..user_text("")
            },
            members(&[("id", json!(id))]),
        )
    };
    let rows = [
        ("developer item", vec![1], "developer"),
        ("system item", vec![], "system"),
    ];
    for (row, developer_turns, role) in rows {
        // Arrange
        let mut req = responses_request(vec![
            user_text("hi"),
            kept("msg_dev_1", "be brief"),
            user_text("again"),
        ]);
        req.routectl_internal.responses_developer_turns = developer_turns;

        // Act
        let wire = translate_to_json(&cfg_api_key(), &req);

        // Assert
        assert_eq!(
            wire["input"][1],
            json!({"type": "message", "role": role, "id": "msg_dev_1",
                   "content": [{"type": "input_text", "text": "be brief"}]}),
            "{row}: {wire}"
        );
        assert_eq!(wire["instructions"], json!(""), "{row}: {wire}");
    }
}

/// With many kept system turns, exactly the recorded ones go out as
/// `developer` on api-key, each at its own position.
#[test]
fn many_kept_system_turns_take_the_developer_role_exactly_where_recorded() {
    // Arrange
    const TURNS: usize = 64;
    let kept = |index: usize| {
        with_members(
            Message {
                role: Role::System,
                content: MessageContent::Text(format!("rule {index}")),
                ..user_text("")
            },
            members(&[("id", json!(format!("msg_{index}")))]),
        )
    };
    let mut req = responses_request((0..TURNS).map(kept).collect());
    let recorded: Vec<usize> = (0..TURNS).filter(|index| index % 3 != 1).collect();
    req.routectl_internal.responses_developer_turns = recorded.clone();

    // Act
    let wire = translate_to_json(&cfg_api_key(), &req);

    // Assert
    let roles: Vec<&str> = (0..TURNS)
        .map(|index| wire["input"][index]["role"].as_str().expect("role"))
        .collect();
    let expected: Vec<&str> = (0..TURNS)
        .map(|index| {
            if recorded.contains(&index) {
                "developer"
            } else {
                "system"
            }
        })
        .collect();
    assert_eq!(roles, expected, "{wire}");
}

const LATER_DEVELOPER_TEXT: &str = "<model_switch>now on another model</model_switch>";

/// The shape a Codex client sends after a model switch: two leading
/// developer turns, a tool round trip, then one more developer turn, with
/// no top-level system.
fn model_switch_conversation(later: Option<&str>) -> Vec<Message> {
    let mut messages = vec![
        system_text("permissions"),
        system_text("environment"),
        user_text("first ask"),
        user_text("second ask"),
        assistant_tool_calls(json!({"q": "x"})),
        tool_message("call_7", "found it"),
        assistant_text("done"),
    ];
    messages.extend(later.map(system_text));
    messages.push(user_text("continue"));
    messages
}

/// [`model_switch_conversation`] as the Responses ingress hands it over: the
/// two leading turns are in `system`, and the later one is message 5.
fn model_switch_request(later: Option<&str>) -> ChatRequest {
    let mut req = responses_request(model_switch_conversation(later).split_off(2));
    req.system = Some(SystemContent::Text("permissions\nenvironment".into()));
    req
}

/// The role-rewrite declarations among `edits`.
fn role_rewrites(edits: &[DeclaredRequestEdit]) -> Vec<DeclaredRequestEdit> {
    edits
        .iter()
        .filter(|(_, path, _)| path.ends_with("/role"))
        .cloned()
        .collect()
}

/// Only the leading run of system turns joins `instructions`; a later one
/// rides `input[]` at its position: `developer` when the ingress recorded it
/// as a developer item, and on ChatGPT-OAuth, whose backend refuses a
/// `system` input message, also when it did not, with the role change
/// declared. Every other surface keeps the client's `system`, undeclared.
#[test]
fn a_later_system_turn_rides_in_place_and_only_the_leading_run_joins_instructions() {
    use routectl_core::wire_check::{EditKind, EditSite};
    let declared_rewrite = vec![(
        EditSite::AuthSurfaceGate,
        "/input/*/role".to_string(),
        EditKind::Rewrite,
    )];
    let rows = [
        (
            "chatgpt-oauth, recorded developer",
            cfg(),
            vec![5],
            "developer",
            vec![],
        ),
        (
            "chatgpt-oauth, not recorded",
            cfg(),
            vec![],
            "developer",
            declared_rewrite,
        ),
        (
            "api-key, recorded developer",
            cfg_api_key(),
            vec![5],
            "developer",
            vec![],
        ),
        (
            "api-key, not recorded",
            cfg_api_key(),
            vec![],
            "system",
            vec![],
        ),
        (
            "bedrock-mantle, recorded developer",
            cfg_bedrock_mantle(),
            vec![5],
            "developer",
            vec![],
        ),
        (
            "bedrock-mantle, not recorded",
            cfg_bedrock_mantle(),
            vec![],
            "system",
            vec![],
        ),
    ];
    for (row, cfg, developer_turns, role, declared) in rows {
        // Arrange
        let mut req = model_switch_request(Some(LATER_DEVELOPER_TEXT));
        req.routectl_internal.responses_developer_turns = developer_turns;

        // Act
        let (wire, edits) = translate_declaring(&cfg, &req);

        // Assert
        assert_eq!(
            wire["instructions"],
            json!("permissions\nenvironment"),
            "{row}: {wire}"
        );
        assert_eq!(
            wire["input"],
            json!([
                {"type": "message", "role": "user",
                 "content": [{"type": "input_text", "text": "first ask"}]},
                {"type": "message", "role": "user",
                 "content": [{"type": "input_text", "text": "second ask"}]},
                {"type": "function_call", "call_id": "call_7", "name": "lookup",
                 "arguments": "{\"q\":\"x\"}"},
                {"type": "function_call_output", "call_id": "call_7", "output": "found it"},
                {"type": "message", "role": "assistant",
                 "content": [{"type": "output_text", "text": "done"}]},
                {"type": "message", "role": role,
                 "content": [{"type": "input_text", "text": LATER_DEVELOPER_TEXT}]},
                {"type": "message", "role": "user",
                 "content": [{"type": "input_text", "text": "continue"}]},
            ]),
            "{row}: {wire}"
        );
        assert_eq!(role_rewrites(&edits), declared, "{row}");
    }
}

/// A system turn sent as `developer` for ChatGPT-OAuth is declared a role
/// rewrite at the client's own message index: the later turn, and a leading
/// turn that stays in place for its image, but never a leading turn lifted
/// into `instructions`. The Chat ingress's index record names the client's
/// index once its own lift removed a turn.
#[test]
fn a_system_turn_sent_as_developer_is_declared_at_the_clients_message_index() {
    use routectl_core::RequestProvenance;
    use routectl_core::wire_check::{EditKind, EditSite};
    let image_turn = Message {
        content: MessageContent::Parts(vec![
            text_part("match this"),
            ContentPart::Known(KnownContentPart::ImageUrl {
                image_url: json!({"url": "https://example.com/a.png"}),
                cache_control: None,
                extras: serde_json::Map::new(),
            }),
        ]),
        ..system_text("")
    };
    let rewrite = |path: &str| {
        (
            EditSite::AuthSurfaceGate,
            path.to_string(),
            EditKind::Rewrite,
        )
    };
    let rows = [
        (
            "anthropic ingress",
            RequestProvenance::AnthropicIngress,
            vec![],
            vec![rewrite("/messages/0/role"), rewrite("/messages/3/role")],
        ),
        (
            "chat ingress after its own lift",
            RequestProvenance::OpenaiIngress,
            vec![1, 2, 3, 4, 5],
            vec![rewrite("/messages/1/role"), rewrite("/messages/4/role")],
        ),
    ];
    for (row, provenance, indices, expected) in rows {
        // Arrange
        let mut req = req_with(vec![
            image_turn.clone(),
            system_text("lifted rule"),
            user_text("hi"),
            system_text(LATER_DEVELOPER_TEXT),
            user_text("again"),
        ]);
        req.routectl_internal.provenance = provenance;
        req.routectl_internal.chat_message_indices = indices;

        // Act
        let (wire, edits) = translate_declaring(&cfg(), &req);

        // Assert
        assert_eq!(wire["instructions"], json!("lifted rule"), "{row}: {wire}");
        let roles: Vec<&str> = wire["input"]
            .as_array()
            .expect("input array")
            .iter()
            .map(|item| item["role"].as_str().unwrap_or_default())
            .collect();
        assert_eq!(
            roles,
            ["developer", "user", "developer", "user"],
            "{row}: {wire}"
        );
        assert_eq!(role_rewrites(&edits), expected, "{row}");
    }
}

/// A role rewrite is declared only for a system turn that ships as a
/// `developer` item. A later turn that is wholly the billing block, or has no
/// content, emits no item on ChatGPT-OAuth, so nothing is declared for it:
/// not at the client's index, not under the wildcard. The rows with a turn
/// that ships are the control: the same fixture declares its rewrite.
#[test]
fn a_system_turn_that_emits_no_item_declares_no_role_rewrite() {
    use routectl_core::RequestProvenance;
    use routectl_core::wire_check::{EditKind, EditSite};
    let rewrite = |path: &str| {
        vec![(
            EditSite::AuthSurfaceGate,
            path.to_string(),
            EditKind::Rewrite,
        )]
    };
    let provenances = [
        (
            "anthropic",
            RequestProvenance::AnthropicIngress,
            "/messages/1/role",
        ),
        ("chat", RequestProvenance::OpenaiIngress, "/messages/1/role"),
        (
            "responses",
            RequestProvenance::ResponsesIngress,
            "/input/*/role",
        ),
    ];
    for (ingress, provenance, declared_path) in provenances {
        let rows = [
            (
                "wholly the billing fingerprint",
                system_text(RESPONSES_FINGERPRINT),
                2,
                vec![],
            ),
            ("empty content", system_text(""), 2, vec![]),
            (
                "control: a turn that ships",
                system_text("later rule"),
                3,
                rewrite(declared_path),
            ),
        ];
        for (row, later, items, expected) in rows {
            // Arrange
            let mut req = req_with(vec![user_text("hi"), later, user_text("again")]);
            req.routectl_internal.provenance = provenance;

            // Act
            let (wire, edits) = translate_declaring(&cfg(), &req);

            // Assert
            let input = wire["input"].as_array().expect("input array");
            assert_eq!(input.len(), items, "{ingress}, {row}: {wire}");
            assert!(
                input.iter().all(|item| item["role"] != "system"),
                "{ingress}, {row}: {wire}"
            );
            assert_eq!(role_rewrites(&edits), expected, "{ingress}, {row}");
        }
    }
}

/// On ChatGPT-OAuth `instructions` holds the leading run only, byte for
/// byte, whether a later system turn is absent, present or changed.
#[test]
fn chatgpt_oauth_instructions_ignore_a_later_system_turn() {
    let instructions = |later: Option<&str>| {
        translate_to_json(&cfg(), &model_switch_request(later))["instructions"].clone()
    };

    let without = instructions(None);

    assert_eq!(without, json!("permissions\nenvironment"));
    assert_eq!(instructions(Some(LATER_DEVELOPER_TEXT)), without);
    assert_eq!(instructions(Some("another notice")), without);
}

/// A leading system turn the Responses ingress left in `messages` rides
/// `input[]` even with nothing left that would keep it there, as after a
/// refused member was taken off it: its billing block is withheld in place,
/// counted once, and no rewrite of `instructions` is declared. A library
/// caller's same turn, which nobody lifted, joins `instructions`.
#[test]
fn a_leading_system_turn_the_ingress_left_rides_in_place_without_members() {
    use routectl_core::wire_check::EditSite;
    let strips_instructions = |edits: &[DeclaredRequestEdit]| {
        edits.iter().any(|(site, path, _)| {
            *site == EditSite::ClientFingerprintStrip && path == "/instructions"
        })
    };
    let rows = [
        ("api-key", cfg_api_key(), "system"),
        ("chatgpt-oauth", cfg(), "developer"),
        ("bedrock-mantle", cfg_bedrock_mantle(), "system"),
    ];
    for (row, cfg, role) in rows {
        // Arrange
        let turns = vec![
            system_parts(&[RESPONSES_FINGERPRINT, "be brief"]),
            user_text("hi"),
        ];
        let left = responses_request(turns.clone());
        let library = req_with(turns);
        let before = responses_fingerprint_strip_count();

        // Act
        let (wire, edits) = translate_declaring(&cfg, &left);
        let delta = responses_fingerprint_strip_count() - before;
        let (lifted, lifted_edits) = translate_declaring(&cfg, &library);

        // Assert
        assert_eq!(
            wire["input"][0],
            json!({"type": "message", "role": role,
                   "content": [{"type": "input_text", "text": "be brief"}]}),
            "{row}: {wire}"
        );
        assert_eq!(wire["instructions"], json!(""), "{row}: {wire}");
        assert_eq!(delta, 1, "{row}");
        assert!(!strips_instructions(&edits), "{row}: {edits:?}");
        assert!(
            strips_instructions(&lifted_edits),
            "{row}: {lifted_edits:?}"
        );
        assert_eq!(lifted["instructions"], json!("be brief"), "{row}: {lifted}");
        assert_eq!(lifted["input"][0]["role"], json!("user"), "{row}: {lifted}");
    }
}

/// The developer-turn record names a kept system turn only: a user turn at
/// that index keeps its own role.
#[test]
fn the_developer_turn_record_never_rewrites_a_non_system_turn() {
    // Arrange
    let mut req = responses_request(vec![user_text("hi")]);
    req.routectl_internal.responses_developer_turns = vec![0];

    // Act
    let wire = translate_to_json(&cfg(), &req);

    // Assert
    assert_eq!(wire["input"][0]["role"], json!("user"), "{wire}");
}

/// The api-key surface forwards a top-level extras key outside the
/// allowlist; one naming a field routectl writes is withheld, declared and
/// counted instead of overriding it.
#[test]
fn api_key_forwards_unlisted_top_level_members_but_never_a_managed_one() {
    use routectl_core::wire_check::{EditKind, EditSite};
    // Arrange
    let mut req = responses_request(vec![user_text("hi")]);
    req.provider_extras = Some(json!({
        "safety_identifier": "user-7",
        "model": "forged",
        "instructions": "forged",
        "max_tokens": 9,
    }));
    let before = responses_drop_count(CARRIER_CLASS);

    // Act
    let (wire, edits) = translate_declaring(&cfg_api_key(), &req);

    // Assert
    assert_eq!(responses_drop_count(CARRIER_CLASS) - before, 1, "{wire}");
    assert_eq!(wire["safety_identifier"], json!("user-7"), "{wire}");
    assert_eq!(wire["model"], json!("gpt-5"), "{wire}");
    assert_eq!(wire["instructions"], json!(""), "{wire}");
    assert!(wire.get("max_tokens").is_none(), "{wire}");
    for key in ["/model", "/instructions", "/max_tokens"] {
        let strip = (
            EditSite::ManagedExtrasStrip,
            key.to_owned(),
            EditKind::Remove,
        );
        assert!(edits.contains(&strip), "{key}: {edits:?}");
    }
    assert!(
        !edits
            .iter()
            .any(|(_, path, _)| path == "/safety_identifier"),
        "a forwarded member is no edit: {edits:?}"
    );
}

/// The ChatGPT-OAuth and Bedrock Mantle surfaces keep the allowlist: an
/// unlisted top-level key is absent, declared as an auth-surface Remove, and
/// the request counts once however many it withheld, alongside one
/// `lane_seen`.
#[test]
fn top_level_members_outside_the_forwarded_set_are_withheld_declared_and_counted_once() {
    use routectl_core::wire_check::{EditKind, EditSite};
    let rows = [
        (
            "chatgpt-oauth one key",
            cfg(),
            json!({"safety_identifier": "u"}),
        ),
        (
            "chatgpt-oauth two keys",
            cfg(),
            json!({"safety_identifier": "u", "truncation": "auto"}),
        ),
        (
            "bedrock-mantle",
            cfg_bedrock_mantle(),
            json!({"safety_identifier": "u"}),
        ),
    ];
    for (row, cfg, extras) in rows {
        // Arrange
        let mut req = responses_request(vec![carried_user_turn()]);
        req.provider_extras = Some(extras.clone());
        let drops_before = responses_drop_count(CARRIER_CLASS);
        let seen_before = responses_lane_seen_count();

        // Act
        let (wire, edits) = translate_declaring(&cfg, &req);

        // Assert
        assert_eq!(
            responses_drop_count(CARRIER_CLASS) - drops_before,
            1,
            "{row}"
        );
        assert_eq!(responses_lane_seen_count() - seen_before, 1, "{row}");
        for key in extras.as_object().expect("object").keys() {
            assert!(wire.get(key).is_none(), "{row}: {wire}");
            let gate = (
                EditSite::AuthSurfaceGate,
                format!("/{key}"),
                EditKind::Remove,
            );
            assert!(edits.contains(&gate), "{row} {key}: {edits:?}");
        }
    }
}

/// Positive control for the row above: a request whose extras are all on
/// the allowlist, or that carries members only on its messages, counts
/// nothing on ChatGPT-OAuth.
#[test]
fn allowlisted_extras_and_message_members_count_no_withhold() {
    // Arrange
    let mut req = responses_request(vec![carried_user_turn()]);
    req.provider_extras = Some(json!({"service_tier": "flex", "prompt_cache_key": "k"}));

    // Act
    let wire = crate::translation_drop_metrics::assert_lane_ran_uncounted(
        "openai-responses",
        CARRIER_CLASS,
        || translate_to_json(&cfg(), &req),
    );

    // Assert
    assert_eq!(wire["service_tier"], json!("flex"), "{wire}");
    assert_eq!(wire["input"][0]["id"], json!("msg_user_1"), "{wire}");
}

/// A top-level key from another ingress dialect, alone on its request,
/// stays off every surface, is declared removed at its own pointer, and
/// counts the request once as a foreign-dialect extra, never as this
/// lane's own withhold. An allowlisted key every surface applies is
/// neither declared nor counted.
#[test]
fn an_isolated_top_level_key_from_another_dialect_is_declared_and_counted_once() {
    use routectl_core::RequestProvenance;
    use routectl_core::wire_check::{EditKind, EditSite};
    for (surface, cfg) in [
        ("api-key", cfg_api_key()),
        ("chatgpt-oauth", cfg()),
        ("bedrock-mantle", cfg_bedrock_mantle()),
    ] {
        for provenance in [
            RequestProvenance::AnthropicIngress,
            RequestProvenance::OpenaiIngress,
        ] {
            // Arrange
            let row = format!("{surface} {provenance:?}");
            let mut req = req_with(vec![user_text("hi")]);
            req.routectl_internal.provenance = provenance;
            req.provider_extras = Some(json!({"context_management": {"edits": []},
                                              "service_tier": "flex"}));
            let foreign_before = responses_drop_count("foreign_dialect_extra");
            let withheld_before = responses_drop_count(CARRIER_CLASS);

            // Act
            let (wire, edits) = translate_declaring(&cfg, &req);

            // Assert
            assert!(wire.get("context_management").is_none(), "{row}: {wire}");
            let removed = (
                EditSite::ManagedExtrasStrip,
                "/context_management".to_owned(),
                EditKind::Remove,
            );
            assert!(edits.contains(&removed), "{row}: {edits:?}");
            assert!(
                !edits.iter().any(|(_, path, _)| path == "/service_tier"),
                "{row}: an applied key is not withheld: {edits:?}"
            );
            assert_eq!(
                responses_drop_count("foreign_dialect_extra") - foreign_before,
                1,
                "{row}"
            );
            assert_eq!(
                responses_drop_count(CARRIER_CLASS) - withheld_before,
                0,
                "{row}"
            );
        }
    }
}

/// A tool turn whose two text parts each carry `extras`, as the Responses
/// ingress builds it from a `function_call_output` with two text items.
fn tool_output_turn(first: serde_json::Map<String, Value>) -> Message {
    tool_message_parts(
        "c1",
        vec![
            carried_text_part("4", first),
            carried_text_part("2", serde_json::Map::new()),
        ],
    )
}

/// A tool output whose text parts carry a member keeps its items on the
/// first-party surfaces, the member on its item; the same output with no
/// member, a member from another dialect, or the Mantle surface, which
/// withholds and declares it, keeps the flat string or loses the member.
#[test]
fn a_tool_output_text_member_rides_its_item_on_the_first_party_surfaces_only() {
    use routectl_core::wire_check::{EditKind, EditSite};
    let member = || members(&[("zz_item_future", json!({"k": "caf\u{e9}"}))]);
    let carried_items = json!([
        {"type": "input_text", "text": "4", "zz_item_future": {"k": "caf\u{e9}"}},
        {"type": "input_text", "text": "2"}]);
    let withheld_items = json!([
        {"type": "input_text", "text": "4"},
        {"type": "input_text", "text": "2"}]);
    // (row, surface, request, expected output, withhold declared)
    let rows = [
        (
            "api-key",
            cfg_api_key(),
            responses_request(vec![user_text("hi"), tool_output_turn(member())]),
            carried_items.clone(),
            false,
        ),
        (
            "chatgpt-oauth",
            cfg(),
            responses_request(vec![user_text("hi"), tool_output_turn(member())]),
            carried_items,
            false,
        ),
        (
            "bedrock-mantle",
            cfg_bedrock_mantle(),
            responses_request(vec![user_text("hi"), tool_output_turn(member())]),
            withheld_items,
            true,
        ),
        (
            "no member",
            cfg_api_key(),
            responses_request(vec![
                user_text("hi"),
                tool_output_turn(serde_json::Map::new()),
            ]),
            json!("4\n2"),
            false,
        ),
        (
            "another dialect",
            cfg_api_key(),
            {
                let mut req = responses_request(vec![user_text("hi"), tool_output_turn(member())]);
                req.routectl_internal.provenance = routectl_core::RequestProvenance::OpenaiIngress;
                req
            },
            json!("4\n2"),
            false,
        ),
    ];
    for (row, cfg, req, expected, declared) in rows {
        // Act
        let (wire, edits) = translate_declaring(&cfg, &req);

        // Assert
        assert_eq!(wire["input"][1]["output"], expected, "{row}: {wire}");
        let withhold = (
            EditSite::AuthSurfaceGate,
            "/input/*/output/*/zz_item_future".to_owned(),
            EditKind::Remove,
        );
        assert_eq!(edits.contains(&withhold), declared, "{row}: {edits:?}");
    }
}
