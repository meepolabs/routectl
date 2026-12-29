// A member a Responses client put on a message item or on one of its parts,
// refused by a provider of the same format: left out, sent again once, learned
// and left out of the next turn, whose history holds it again.
// An `include!`d FRAGMENT of `field_repair_config_value_tests.rs`, inside its
// `config_value` module, sharing the formats, seats and readers.

const LOCAL_RESPONSES: &str = "format = \"openai-responses\"\n\
    base_url = \"http://localhost:18080/v1\"\ncredential = \"literal:k\"\nauth = \"bearer\"\n";

/// A turn whose history holds a reply of two parts and a tool's output, as the
/// client sent it.
fn history() -> Value {
    let cited = json!([{"type": "url_citation", "start_index": 0, "end_index": 5,
        "url": "https://example.com/caf\u{e9}", "title": "t"}]);
    json!([
        {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "hello"}]},
        {"type": "message", "role": "assistant", "id": "msg_1", "status": "completed",
         "phase": "final_answer", "zz_note": 1, "content": [
            {"type": "output_text", "text": "earlier", "annotations": cited, "zz_mark": 1},
            {"type": "output_text", "text": "later", "annotations": []}]},
        {"type": "function_call", "call_id": "call_1", "name": "lookup", "arguments": "{}"},
        {"type": "function_call_output", "call_id": "call_1", "id": "fco_1", "output": [
            {"type": "input_text", "text": "found", "annotations": []}]},
        {"type": "message", "role": "user", "id": "msg_2",
         "content": [{"type": "input_text", "text": "again"}]}
    ])
}

/// The members of `node` outside `typed`.
fn others(node: &Value, typed: &[&str]) -> serde_json::Map<String, Value> {
    let members = node.as_object().expect("an object").iter();
    members
        .filter(|(key, _)| !typed.contains(&key.as_str()))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

/// [`history`] as the Responses ingress parses it.
fn replying() -> ChatRequest {
    let input = history();
    let parts = |content: &Value| {
        let parts = content.as_array().expect("a list").iter();
        MessageContent::Parts(
            parts
                .map(|part| {
                    routectl_core::ContentPart::Known(routectl_core::KnownContentPart::Text {
                        text: part["text"].as_str().expect("a text").into(),
                        citations: None,
                        cache_control: None,
                        extras: others(part, &["type", "text"]),
                    })
                })
                .collect(),
        )
    };
    let mut req = request(From::ResponsesIngress, &json!({}));
    let blank = req.messages[0].clone();
    let message = |role, at: usize| Message {
        role,
        content: parts(&input[at]["content"]),
        extras: others(&input[at], &["type", "role", "content"]),
        ..blank.clone()
    };
    req.messages = vec![
        message(Role::User, 0),
        Message {
            tool_calls: Some(vec![json!({"id": "call_1", "type": "function",
                "function": {"name": "lookup", "arguments": "{}"}})]),
            ..message(Role::Assistant, 1)
        },
        Message {
            role: Role::Tool,
            content: parts(&input[3]["output"]),
            tool_call_id: Some("call_1".into()),
            extras: others(&input[3], &["type", "call_id", "output"]),
            ..blank.clone()
        },
        message(Role::User, 4),
    ]
    .into();
    as_sent(req, |client| client["input"] = input)
}

/// `path` as a refusal names it, as a pointer into the body.
fn pointer_of(path: &str) -> String {
    format!(
        "/{}",
        path.replace("].", "/")
            .replace(['[', '.'], "/")
            .replace(']', "")
    )
}

/// Refuse `path` in either wording whenever the body holds it.
fn refusing_member(path: &'static str, is_unknown: bool) -> Arc<Refusing> {
    let pointer = pointer_of(path);
    Refusing::new(RESPONSES, move |body| {
        body.pointer(&pointer)
            .map(|_| either_refusal(is_unknown, path))
    })
}

/// Whole and streamed, in both wordings: the refused member goes from every node
/// at its position and nothing else does, a tool's output included; the next turn
/// is sent once without it, and the wire check explains each loss.
///
/// Mutation checks: give `Carrier::Message` or `Carrier::Part` no Responses
/// position -> red; declare the removal under another pointer -> red; ignore the
/// role in `holds_parts` -> red on `annotations`.
#[tokio::test]
async fn a_refused_member_of_a_past_reply_is_left_out_and_the_next_turn_is_not_refused() {
    // (the refused path, its verdict's path, every place that loses it)
    let rows: [(&'static str, &str, &[&str]); 6] = [
        ("input[1].zz_note", "input.zz_note", &["/input/1"]),
        (
            "input[1].id",
            "input.id",
            &["/input/1", "/input/3", "/input/4"],
        ),
        ("input[1].status", "input.status", &["/input/1"]),
        ("input[1].phase", "input.phase", &["/input/1"]),
        (
            "input[1].content[0].zz_mark",
            "input.content.zz_mark",
            &["/input/1/content/0"],
        ),
        (
            "input[1].content[0].annotations",
            "input.content.annotations",
            &["/input/1/content/0", "/input/1/content/1"],
        ),
    ];
    for (path, dotted, places) in rows {
        for (is_unknown, stream) in [(false, false), (false, true), (true, false), (true, true)] {
            let name = format!("{path} unknown {is_unknown} stream {stream}");
            let seat = refusing_member(path, is_unknown);
            let router = router_of(RESPONSES, "", &seat);

            let first = turn(&router, replying(), stream).await;
            let second = turn(&router, replying(), stream).await;

            assert!(first.served && second.served, "{name}");
            let bodies = seat.inner.bodies();
            let mut kept = bodies[0].clone();
            let leaf = dotted.rsplit('.').next().expect("a name");
            for place in places {
                let node = kept.pointer_mut(place).and_then(Value::as_object_mut);
                assert!(node.expect(place).remove(leaf).is_some(), "{name}: premise");
            }
            assert_eq!(bodies[1..], [kept.clone(), kept], "{name}");
            assert_eq!(first.learned(), [key(dotted)], "{name}");
            let [repair] = first.meta.field_repairs.as_slice() else {
                panic!("{name}: one record");
            };
            assert_eq!(repair.member_path.as_deref(), Some(dotted), "{name}");
            assert!(second.meta.field_repairs.is_empty(), "{name}");
            let losses = unexplained(&router);
            assert!(
                !losses.iter().any(|loss| loss.contains("input")),
                "{name}: {losses:?}"
            );
            let (_, effect) = router.shown_refusal_for_tests(RESPONSES.lane, &key(dotted));
            assert_eq!(effect, Some("removed"), "{name}");
        }
    }
}

/// A typed member, a place above or below a carried one, and a refused value stay
/// in the body: one call, and the client gets the refusal.
#[tokio::test]
async fn what_is_no_member_of_the_client_on_a_past_reply_is_never_removed() {
    for path in [
        "input[1].type",
        "input[1].role",
        "input[1].content",
        "input[1].content[0].type",
        "input[1].content[0].text",
        "input[1]",
        "input[1].content[0]",
        "input[1].content[0].annotations[0]",
        "input[1].content[0].annotations[0].type",
        "input[1].content[0].annotations[0].url",
        "input[3].output",
        "input[3].output[0].annotations",
    ] {
        for is_unknown in [false, true] {
            let name = format!("{path} unknown {is_unknown}");
            let seat = refusing_member(path, is_unknown);
            let router = router_of(RESPONSES, "", &seat);

            let done = turn(&router, replying(), false).await;

            assert!(!done.served, "{name}");
            assert_eq!(seat.calls(), 1, "{name}");
            assert!(done.learned().is_empty(), "{name}");
        }
    }

    const KIND: &str = "input[1].content[0].annotations[0].type";
    let seat = Refusing::new(RESPONSES, |_| {
        let message = "Invalid value: 'url_citation'. Supported values are: 'file_citation'.";
        Some(openai_error(message, KIND, "invalid_value"))
    });
    let router = router_of(RESPONSES, "", &seat);
    assert!(!turn(&router, replying(), false).await.served);
    assert_eq!(seat.calls(), 1, "a refused value");
}

/// A host that refuses `id`, `status` or `phase` and then the item without it is
/// asked twice; the client gets the second refusal and nothing is learned.
#[tokio::test]
async fn a_host_that_wants_the_member_it_refused_is_asked_twice() {
    for path in ["input[1].id", "input[1].status", "input[1].phase"] {
        for stream in [false, true] {
            let name = format!("{path} stream {stream}");
            let pointer = pointer_of(path);
            let seat = Refusing::new(RESPONSES, move |body| {
                Some(if body.pointer(&pointer).is_some() {
                    unknown_parameter(path)
                } else {
                    let message = format!("Missing required parameter: '{path}'.");
                    openai_error(&message, path, "missing_required_parameter")
                })
            });
            let router = router_of(RESPONSES, "", &seat);

            let done = turn(&router, replying(), stream).await;

            assert!(!done.served, "{name}");
            assert_eq!(seat.calls(), 2, "{name}");
            assert!(done.learned().is_empty(), "{name}");
        }
    }
}

/// A server on this machine gets the same retry on every turn, and nothing is
/// learned.
#[tokio::test]
async fn a_local_server_is_asked_again_without_the_member_on_every_turn() {
    const PATH: &str = "input[1].content[0].annotations";
    let seat = refusing_member(PATH, true);
    let router = router_over(LOCAL_RESPONSES, "", "", None, &[&seat]);

    for _ in 0..2 {
        let done = turn(&router, replying(), false).await;
        assert!(done.served);
        assert!(done.learned().is_empty());
    }

    let bodies = seat.inner.bodies();
    let sent = bodies
        .iter()
        .map(|body| body.pointer(&pointer_of(PATH)).is_some());
    assert_eq!(sent.collect::<Vec<_>>(), [true, false, true, false]);
    assert!(router.learned_capability_snapshot().is_empty());
}

/// A member of a `function_call` item is kept in a record of its own, which no
/// repair edits: its refusal is returned, after one retry at most when a message
/// item carries a member of the same name, and nothing is learned.
#[tokio::test]
async fn a_refused_member_of_a_past_call_is_returned() {
    for (member, calls) in [("zz_call", 1), ("status", 2)] {
        for stream in [false, true] {
            let name = format!("{member} stream {stream}");
            let path = format!("input[2].{member}");
            let pointer = pointer_of(&path);
            let seat = Refusing::new(RESPONSES, move |body| {
                body.pointer(&pointer).map(|_| unknown_parameter(&path))
            });
            let router = router_of(RESPONSES, "", &seat);
            let mut req = replying();
            let entry = routectl_core::schema::ResponsesItemMemberEntry {
                client_pointer: "/input/2".into(),
                members: serde_json::Map::from_iter([(member.to_string(), json!("completed"))]),
            };
            let record = &mut req.routectl_internal.responses_item_members;
            record.function_call.insert("call_1".into(), entry);
            let req = as_sent(req, |client| {
                client["input"][2][member] = json!("completed")
            });

            let done = turn(&router, req, stream).await;

            assert!(!done.served, "{name}");
            assert_eq!(seat.calls(), calls, "{name}");
            assert!(done.learned().is_empty(), "{name}");
        }
    }
}

/// A leading developer item that loses its only member keeps its text: it goes
/// where a developer item without members goes, into `instructions`.
#[tokio::test]
async fn a_leading_developer_item_keeps_its_text_without_its_member() {
    let mut req = request(From::ResponsesIngress, &json!({}));
    let mut messages = req.messages.to_vec();
    messages.insert(
        0,
        Message {
            role: Role::System,
            content: MessageContent::Text("be brief".into()),
            extras: serde_json::Map::from_iter([("id".to_string(), json!("msg_0"))]),
            ..messages[0].clone()
        },
    );
    req.messages = messages.into();
    req.routectl_internal.responses_developer_turns = vec![0];
    let req = as_sent(req, |client| {
        client["input"] = json!([
            {"type": "message", "role": "developer", "id": "msg_0",
             "content": [{"type": "input_text", "text": "be brief"}]},
            {"type": "message", "role": "user", "content": "hello"}]);
    });
    let seat = refusing_member("input[0].id", true);
    let router = router_of(RESPONSES, "", &seat);

    let done = turn(&router, req, false).await;

    assert!(done.served);
    let bodies = seat.inner.bodies();
    assert_eq!(bodies[0]["input"][0]["role"], json!("developer"));
    assert_eq!(
        bodies[1]["instructions"],
        json!("be brief"),
        "{}",
        bodies[1]
    );
    assert_eq!(bodies[1]["input"].as_array().map(Vec::len), Some(1));
}
