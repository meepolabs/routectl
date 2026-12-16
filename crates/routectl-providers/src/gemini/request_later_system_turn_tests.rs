// A system turn after the first conversation turn on Gemini, which has no
// in-message system role: the leading run of system turns joins
// `systemInstruction`, and each later turn's text rides as a text part in the
// adjacent user content, so the instruction prefix does not change when a
// later turn does.
//
// `include!`d into the `tests` module of `request.rs`; imports live there.

fn later_turn_tool_call() -> Message {
    Message {
        tool_calls: Some(vec![json!({
            "id": "call_1",
            "type": "function",
            "function": {"name": "calc", "arguments": "{\"expr\":\"2+2\"}"}
        })]),
        ..make_assistant_null()
    }
}

fn make_assistant_null() -> Message {
    Message {
        content: MessageContent::Null,
        ..make_assistant("unused")
    }
}

fn later_turn_tool_result() -> Message {
    Message {
        role: Role::Tool,
        tool_call_id: Some("call_1".into()),
        ..make_user("4")
    }
}

fn later_turn_request(system: Option<&str>, messages: Vec<Message>) -> ChatRequest {
    ChatRequest {
        model: "gemini-2.5-pro".into(),
        system: system.map(|s| SystemContent::Text(s.into())),
        messages: messages.into(),
        ..Default::default()
    }
}

fn later_turn_body(req: &ChatRequest) -> Value {
    serde_json::to_value(translate("gemini:test", req).expect("translate ok"))
        .expect("the body serializes")
}

fn function_call_part() -> Value {
    json!({"functionCall": {"name": "calc", "args": {"expr": "2+2"}}})
}

fn function_response_part() -> Value {
    json!({"functionResponse": {"name": "calc", "response": {"content": "4"}}})
}

/// Each later system turn lands in the user content next to it; only the
/// leading run and the top-level system reach `systemInstruction`, in
/// today's order (message texts first).
#[test]
fn a_later_system_turn_rides_in_the_adjacent_user_content_on_gemini() {
    struct Row {
        name: &'static str,
        system: Option<&'static str>,
        messages: Vec<Message>,
        want_instruction: Value,
        want_contents: Value,
    }
    let rows = vec![
        Row {
            name: "after a model turn: prepended to the next user content",
            system: Some("rules"),
            messages: vec![
                make_user("hi"),
                make_assistant("hello"),
                make_system("note"),
                make_user("again"),
            ],
            want_instruction: json!({"parts": [{"text": "rules"}]}),
            want_contents: json!([
                {"role": "user", "parts": [{"text": "hi"}]},
                {"role": "model", "parts": [{"text": "hello"}]},
                {"role": "user", "parts": [{"text": "note"}, {"text": "again"}]},
            ]),
        },
        Row {
            name: "after a tool turn: appended to the functionResponse content",
            system: Some("rules"),
            messages: vec![
                make_user("calc"),
                later_turn_tool_call(),
                later_turn_tool_result(),
                make_system("note"),
            ],
            want_instruction: json!({"parts": [{"text": "rules"}]}),
            want_contents: json!([
                {"role": "user", "parts": [{"text": "calc"}]},
                {"role": "model", "parts": [function_call_part()]},
                {"role": "user", "parts": [function_response_part(), {"text": "note"}]},
            ]),
        },
        Row {
            name: "after a user turn: appended to it",
            system: Some("rules"),
            messages: vec![
                make_user("hi"),
                make_system("note"),
                make_assistant("hello"),
            ],
            want_instruction: json!({"parts": [{"text": "rules"}]}),
            want_contents: json!([
                {"role": "user", "parts": [{"text": "hi"}, {"text": "note"}]},
                {"role": "model", "parts": [{"text": "hello"}]},
            ]),
        },
        Row {
            name: "last, after a model turn: a synthesized user content",
            system: Some("rules"),
            messages: vec![
                make_user("hi"),
                make_assistant("hello"),
                make_system("note"),
            ],
            want_instruction: json!({"parts": [{"text": "rules"}]}),
            want_contents: json!([
                {"role": "user", "parts": [{"text": "hi"}]},
                {"role": "model", "parts": [{"text": "hello"}]},
                {"role": "user", "parts": [{"text": "note"}]},
            ]),
        },
        Row {
            name: "before a functionResponse content: after its responses",
            system: Some("rules"),
            messages: vec![
                make_user("calc"),
                later_turn_tool_call(),
                make_system("note"),
                later_turn_tool_result(),
            ],
            want_instruction: json!({"parts": [{"text": "rules"}]}),
            want_contents: json!([
                {"role": "user", "parts": [{"text": "calc"}]},
                {"role": "model", "parts": [function_call_part()]},
                {"role": "user", "parts": [function_response_part(), {"text": "note"}]},
            ]),
        },
        Row {
            name: "leading turns first, then the top-level system, a later one placed",
            system: Some("rules"),
            messages: vec![
                make_system("lead"),
                make_user("hi"),
                make_assistant("hello"),
                make_system("note"),
                make_user("again"),
            ],
            want_instruction: json!({"parts": [{"text": "lead"}, {"text": "rules"}]}),
            want_contents: json!([
                {"role": "user", "parts": [{"text": "hi"}]},
                {"role": "model", "parts": [{"text": "hello"}]},
                {"role": "user", "parts": [{"text": "note"}, {"text": "again"}]},
            ]),
        },
    ];
    for row in rows {
        let body = later_turn_body(&later_turn_request(row.system, row.messages));

        assert_eq!(
            body["systemInstruction"], row.want_instruction,
            "{}: {body}",
            row.name
        );
        assert_eq!(body["contents"], row.want_contents, "{}: {body}", row.name);
    }
}

/// A later system turn after a model turn that calls a function, with no
/// response after it, cannot ride in a user content: the next user content
/// must answer the call. Its text joins `systemInstruction` with the other
/// message texts, before the top-level system.
#[test]
fn a_later_system_turn_with_no_legal_user_neighbor_is_lifted_on_gemini() {
    let req = later_turn_request(
        Some("rules"),
        vec![
            make_user("calc"),
            later_turn_tool_call(),
            make_system("note"),
        ],
    );

    let body = later_turn_body(&req);

    assert_eq!(
        body["systemInstruction"],
        json!({"parts": [{"text": "note"}, {"text": "rules"}]})
    );
    assert_eq!(
        body["contents"],
        json!([
            {"role": "user", "parts": [{"text": "calc"}]},
            {"role": "model", "parts": [function_call_part()]},
        ])
    );
}

/// Two requests that differ only in a later system turn ship byte-identical
/// `systemInstruction` values.
#[test]
fn a_changed_or_absent_later_system_turn_leaves_the_instruction_bytes_unchanged() {
    let with_turn = |later: Option<&str>| {
        let mut messages = vec![
            make_system("lead"),
            make_user("hi"),
            make_assistant("hello"),
        ];
        if let Some(later) = later {
            messages.push(make_system(later));
        }
        messages.push(make_user("again"));
        later_turn_request(Some("rules"), messages)
    };
    let instruction_bytes = |req: &ChatRequest| {
        serde_json::to_vec(&later_turn_body(req)["systemInstruction"])
            .expect("the instruction serializes")
    };

    let baseline = instruction_bytes(&with_turn(Some("reminder one")));
    let changed = instruction_bytes(&with_turn(Some("reminder two")));
    let absent = instruction_bytes(&with_turn(None));

    assert_eq!(
        later_turn_body(&with_turn(Some("reminder one")))["systemInstruction"],
        json!({"parts": [{"text": "lead"}, {"text": "rules"}]})
    );
    assert_eq!(changed, baseline, "a changed later turn moved the prefix");
    assert_eq!(absent, baseline, "an added later turn moved the prefix");
}

/// The billing/attribution block withheld from a later system turn's moved
/// text, the turn's other text kept, counted once for the request.
#[test]
fn a_fingerprint_only_in_a_later_system_turn_is_withheld_from_gemini_and_counted() {
    let req = later_turn_request(
        Some("rules"),
        vec![make_user("hi"), system_with_parts(&["note", FINGERPRINT])],
    );

    let before = gemini_fingerprint_strip_count();
    let body = later_turn_body(&req);
    let after = gemini_fingerprint_strip_count();

    assert_eq!(after - before, 1);
    assert_eq!(
        body["contents"],
        json!([{"role": "user", "parts": [{"text": "hi"}, {"text": "note"}]}])
    );
    assert!(!body.to_string().contains(FINGERPRINT_TELL), "{body}");
}

/// A moved later turn is declared removed at the client's message index; a
/// leading turn and a lifted later turn are not.
#[test]
fn a_moved_later_system_turn_is_declared_at_the_client_index_on_gemini() {
    use routectl_core::wire_check::{EditKind, EditSite, Leg, WireTap};

    let lift_edits = |req: &ChatRequest| {
        let mut req = req.clone();
        let tap = WireTap::default();
        req.routectl_internal.wire_tap = Some(tap.clone());
        translate("gemini:test", &req).expect("translate ok");
        tap.take_request()
            .edits(Leg::Request)
            .iter()
            .filter(|edit| edit.site() == EditSite::SystemMessageLift)
            .map(|edit| (edit.kind(), edit.path().to_string()))
            .collect::<Vec<_>>()
    };
    let moved = later_turn_request(
        None,
        vec![
            make_system("lead"),
            make_user("hi"),
            make_system("note"),
            make_assistant("hello"),
            make_system("again"),
            make_user("more"),
        ],
    );
    let lifted = later_turn_request(
        None,
        vec![
            make_user("calc"),
            later_turn_tool_call(),
            make_system("note"),
        ],
    );

    assert_eq!(
        lift_edits(&moved),
        vec![
            (EditKind::Remove, "/messages/2".to_string()),
            (EditKind::Remove, "/messages/4".to_string()),
        ]
    );
    assert_eq!(lift_edits(&lifted), Vec::new());
}

/// Gemini has no cache marker on the wire, so a later turn whose text part
/// carries one does not move whole: its text rides in the user content, no
/// whole-turn removal is declared, and the marker's loss is counted once.
#[test]
fn a_cache_marked_later_system_turn_is_not_declared_moved_and_is_counted_once() {
    use routectl_core::cache_control::CacheControl;
    use routectl_core::wire_check::{EditSite, Leg, WireTap};

    let mut req = later_turn_request(
        None,
        vec![
            make_user("hi"),
            Message {
                content: MessageContent::Parts(vec![ContentPart::Known(KnownContentPart::Text {
                    text: "note".into(),
                    citations: None,
                    cache_control: Some(CacheControl::ephemeral_5m()),
                    extras: serde_json::Map::new(),
                })]),
                ..make_system("unused")
            },
        ],
    );
    let tap = WireTap::default();
    req.routectl_internal.wire_tap = Some(tap.clone());

    let before = gemini_drop_count("cache_control_unsupported");
    let body = later_turn_body(&req);
    let after = gemini_drop_count("cache_control_unsupported");
    let lifts: Vec<_> = tap
        .take_request()
        .edits(Leg::Request)
        .iter()
        .filter(|edit| edit.site() == EditSite::SystemMessageLift)
        .map(|edit| edit.path().to_string())
        .collect();

    assert_eq!(
        body["contents"],
        json!([{"role": "user", "parts": [{"text": "hi"}, {"text": "note"}]}])
    );
    assert_eq!(lifts, Vec::<String>::new());
    assert_eq!(after - before, 1);
}
