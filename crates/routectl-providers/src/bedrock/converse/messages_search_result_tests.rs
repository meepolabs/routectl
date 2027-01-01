// A client's `search_result` blocks on the Converse egress: which ones go out
// as `searchResult`, and that every other one goes out as it did before there
// was such a block. Imports live in the host `messages_tests.rs`.

/// A search result as a Messages client writes it, holding `text`.
fn found(text: &str, citations: Option<Value>) -> Value {
    let mut block = json!({"type": "search_result", "source": "https://example.com/a",
        "title": "A", "content": [{"type": "text", "text": text}]});
    if let Some(citations) = citations {
        block["citations"] = citations;
    }
    block
}

fn citing(text: &str) -> Value {
    found(text, Some(json!({"enabled": true})))
}

fn plain_found(text: &str) -> Value {
    found(text, None)
}

/// `found(text)` as Converse takes it.
fn sent(text: &str, cites: bool) -> Value {
    let mut block = json!({"source": "https://example.com/a", "title": "A",
        "content": [{"text": text}]});
    if cites {
        block["citations"] = json!({"enabled": true});
    }
    json!({"searchResult": block})
}

fn user(content: Value) -> Value {
    json!({"role": "user", "content": content})
}

fn call(id: &str) -> Value {
    json!({"role": "assistant", "content": [
        {"type": "tool_use", "id": id, "name": "look", "input": {}}]})
}

/// The client turn answering `id` with `content`, as a Messages client writes it.
fn answered(id: &str, content: Value) -> Value {
    user(json!([{"type": "tool_result", "tool_use_id": id, "content": content}]))
}

/// The same turn as a Chat client writes it.
fn tool_message(id: &str, content: Value) -> Value {
    json!({"role": "tool", "tool_call_id": id, "content": content})
}

fn parsed(messages: Value) -> Vec<Message> {
    serde_json::from_value(messages).expect("messages parse")
}

/// The `messages` of the Converse body built for a client's `messages`.
fn converse_messages(messages: Value) -> Value {
    built_body(parsed(messages))["messages"].clone()
}

/// The `content` of every `toolResult` of the built body, in order.
fn results_sent(messages: Value) -> Vec<Value> {
    converse_messages(messages)
        .as_array()
        .expect("messages")
        .iter()
        .flat_map(|m| m["content"].as_array().expect("content").clone())
        .filter_map(|block| block.pointer("/toolResult/content").cloned())
        .collect()
}

/// What a tool result holding `blocks` sent before Converse's own block was
/// used for one: each part no other member holds, as JSON.
fn as_json(blocks: &[Value]) -> Value {
    blocks.iter().map(|block| json!({"json": block})).collect()
}

#[test]
fn a_search_result_that_is_not_complete_goes_out_as_before_in_every_place() {
    let without = |key: &str| {
        let mut block = plain_found("x");
        block.as_object_mut().expect("an object").remove(key);
        block
    };
    let with = |key: &str, value: Value| {
        let mut block = plain_found("x");
        block[key] = value;
        block
    };
    let image = json!({"type": "image", "source": {"type": "url", "url": "https://example.com/i"}});
    let rows = [
        ("no source", without("source")),
        ("source no string", with("source", json!(7))),
        ("empty source", with("source", json!(""))),
        ("no title", without("title")),
        ("title null", with("title", Value::Null)),
        ("empty title", with("title", json!(""))),
        ("no content", without("content")),
        ("content a string", with("content", json!("x"))),
        ("content empty", with("content", json!([]))),
        (
            "an element with no type",
            with("content", json!([{"text": "x"}])),
        ),
        (
            "text no string",
            with("content", json!([{"type": "text", "text": 7}])),
        ),
        (
            "an image beside the text",
            with("content", json!([{"type": "text", "text": "x"}, image])),
        ),
    ];
    for (name, block) in rows {
        // Act
        let in_message = converse_messages(json!([user(json!([block]))]));
        let raw = results_sent(json!([answered("t1", json!([block]))]));
        let raw_object = results_sent(json!([answered("t1", block.clone())]));
        let parts = results_sent(json!([tool_message("t1", json!([block]))]));

        // Assert
        let mut members = block.clone();
        members.as_object_mut().expect("an object").remove("type");
        assert_eq!(
            in_message,
            json!([user(json!([{"search_result": members}]))]),
            "{name}"
        );
        let before = as_json(std::slice::from_ref(&block));
        assert_eq!(raw, std::slice::from_ref(&before), "{name}: raw list");
        assert_eq!(
            raw_object,
            std::slice::from_ref(&before),
            "{name}: raw object"
        );
        assert_eq!(parts, [before], "{name}: parts");
    }
}

/// Converse takes a tool result of search results alone, so one part of any
/// other kind keeps the whole of it as it was.
#[test]
fn a_tool_result_holding_anything_else_goes_out_as_before() {
    let image = json!({"type": "image",
        "source": {"type": "base64", "media_type": "image/png", "data": "AAAA"}});
    let document = json!({"type": "document", "title": "Notes",
        "source": {"type": "base64", "media_type": "application/pdf", "data": "AAAA"}});
    let block = plain_found("x");
    let rows = [
        (
            "text",
            json!({"type": "text", "text": "t"}),
            json!({"text": "t"}),
        ),
        (
            "data",
            json!({"type": "custom", "n": 1}),
            json!({"json": {"type": "custom", "n": 1}}),
        ),
        (
            "image",
            image,
            json!({"image": {"format": "png", "source": {"bytes": "AAAA"}}}),
        ),
        (
            "document",
            document,
            json!({"document": {"format": "pdf", "name": "Notes", "source": {"bytes": "AAAA"}}}),
        ),
    ];
    for (name, other, other_sent) in rows {
        for (order, content, want) in [
            (
                "first",
                json!([other, block]),
                json!([other_sent, {"json": block}]),
            ),
            (
                "last",
                json!([block, other]),
                json!([{"json": block}, other_sent]),
            ),
        ] {
            let raw = results_sent(json!([answered("t1", content.clone())]));
            let parts = results_sent(json!([tool_message("t1", content)]));
            assert_eq!(raw, std::slice::from_ref(&want), "{name} {order}: raw");
            assert_eq!(parts, [want], "{name} {order}: parts");
        }
    }
}

#[test]
fn several_search_results_and_texts_keep_their_order() {
    let mut second = plain_found("caf\u{e9}");
    second["content"] = json!([{"type": "text", "text": "caf\u{e9}"},
        {"type": "text", "text": ""}, {"type": "text", "text": "\u{6771}"}]);
    let content = json!([plain_found("a"), second, plain_found("c")]);
    let mut second_sent = sent("caf\u{e9}", false);
    second_sent["searchResult"]["content"] =
        json!([{"text": "caf\u{e9}"}, {"text": ""}, {"text": "\u{6771}"}]);
    let want = json!([sent("a", false), second_sent, sent("c", false)]);

    assert_eq!(
        converse_messages(json!([user(content.clone())])),
        json!([user(want.clone())])
    );
    assert_eq!(
        results_sent(json!([answered("t1", content.clone())])),
        std::slice::from_ref(&want)
    );
    assert_eq!(results_sent(json!([tool_message("t1", content)])), [want]);
}

/// The setting is read as a document's: only an explicit `true` is sent.
#[test]
fn the_citations_setting_is_read_as_a_documents_is() {
    let rows = [
        ("on", Some(json!({"enabled": true})), true, false),
        ("off", Some(json!({"enabled": false})), false, false),
        ("absent", None, false, false),
        (
            "malformed",
            Some(json!({"enabled": "\u{7}yes"})),
            false,
            true,
        ),
    ];
    for (name, citations, cites, warns) in rows {
        let block = found("x", citations);
        for messages in [
            json!([user(json!([block]))]),
            json!([answered("t1", json!([block]))]),
            json!([tool_message("t1", json!([block]))]),
        ] {
            // Act
            let mut body = Value::Null;
            let events = capture_events(|| body = converse_messages(messages.clone()));

            // Assert
            let first = &body[0]["content"][0];
            let block = first.pointer("/toolResult/content/0").unwrap_or(first);
            assert_eq!(*block, sent("x", cites), "{name}");
            let warned = events
                .iter()
                .filter(|e| e.level == tracing::Level::WARN)
                .filter(|e| e.message.contains("dropping unrecognized citations value"))
                .count();
            assert_eq!(warned, usize::from(warns), "{name}: {events:?}");
        }
    }
}

/// Converse takes one citations setting on all search results of a request.
/// The first one sent sets it; a tool result with the other goes out as before.
#[test]
fn a_tool_result_with_the_other_citations_setting_goes_out_as_before() {
    let (on, off) = (citing("on"), plain_found("off"));
    let (on_sent, off_sent) = (sent("on", true), sent("off", false));
    let json_of = |block: &Value| as_json(std::slice::from_ref(block));
    let malformed = found("odd", Some(json!("yes")));
    let rows = [
        (
            "both in one",
            json!([answered("t1", json!([on, off]))]),
            vec![as_json(&[on.clone(), off.clone()])],
        ),
        (
            "both in one do not set it",
            json!([
                answered("t1", json!([on, off])),
                answered("t2", json!([off]))
            ]),
            vec![as_json(&[on.clone(), off.clone()]), json!([off_sent])],
        ),
        (
            "on, then off, then on",
            json!([
                answered("t1", json!([on])),
                answered("t2", json!([off])),
                answered("t3", json!([on]))
            ]),
            vec![json!([on_sent]), json_of(&off), json!([on_sent])],
        ),
        (
            "off, then on",
            json!([answered("t1", json!([off])), answered("t2", json!([on]))]),
            vec![json!([off_sent]), json_of(&on)],
        ),
        (
            "malformed counts as off",
            json!([
                answered("t1", json!([malformed, off])),
                answered("t2", json!([on]))
            ]),
            vec![json!([sent("odd", false), off_sent]), json_of(&on)],
        ),
        (
            "a message block first",
            json!([user(json!([on])), answered("t1", json!([off]))]),
            vec![json_of(&off)],
        ),
        (
            "a message block after it",
            json!([answered("t1", json!([off])), user(json!([on]))]),
            vec![json!([off_sent])],
        ),
        (
            "tool messages of a Chat client",
            json!([
                tool_message("t1", json!([on])),
                tool_message("t2", json!([off]))
            ]),
            vec![json!([on_sent]), json_of(&off)],
        ),
        (
            "an error does not set it",
            json!([
                user(json!([{"type": "tool_result", "tool_use_id": "t1",
                    "is_error": true, "content": [on]}])),
                answered("t2", json!([off]))
            ]),
            vec![json_of(&on), json!([off_sent])],
        ),
    ];
    for (name, messages, want) in rows {
        assert_eq!(results_sent(messages), want, "{name}");
    }
}

/// Message blocks have no other form that works, so each goes out as asked.
#[test]
fn message_blocks_go_out_whatever_their_citations_setting() {
    let body = converse_messages(json!([user(json!([citing("a"), plain_found("b")]))]));

    assert_eq!(
        body,
        json!([user(json!([sent("a", true), sent("b", false)]))])
    );
}

/// Converse takes only text in a tool result that is an error.
#[test]
fn a_failed_tool_result_goes_out_as_before() {
    let block = plain_found("x");
    for (name, is_error, want) in [
        ("error", json!(true), as_json(std::slice::from_ref(&block))),
        ("success", json!(false), json!([sent("x", false)])),
    ] {
        let turn = user(json!([{"type": "tool_result", "tool_use_id": "t1",
            "is_error": is_error, "content": [block]}]));
        assert_eq!(results_sent(json!([turn])), [want], "{name}");
    }
}

/// Media bytes never ride a tool result as text, inside a search result either.
#[test]
fn a_search_result_of_media_bytes_in_a_tool_result_keeps_its_placeholder() {
    let mut block = plain_found("x");
    block["source"] = json!("data:image/png;base64,AAAA");
    let placeholder = json!([{"text": crate::tool_result_blocks::MEDIA_OMITTED_PLACEHOLDER}]);
    assert_eq!(
        results_sent(json!([answered("t1", json!([block]))])),
        [placeholder]
    );
}

/// A marker on the block itself is a cache point beside it, or beside the tool
/// result of a Chat client. One inside a Messages client's tool result is not
/// carried, as for any other part there. Members Converse has none of are left
/// out.
#[test]
fn a_marker_on_a_search_result_goes_where_it_does_for_any_other_part() {
    let mut block = plain_found("x");
    block["cache_control"] = json!({"type": "ephemeral"});
    block["context"] = json!("c");
    block["content"][0]["cache_control"] = json!({"type": "ephemeral"});
    let point = json!({"cachePoint": {"type": "default", "ttl": "5m"}});
    let result = json!({"toolResult": {"toolUseId": "t1", "content": [sent("x", false)]}});
    let rows = [
        (
            "message",
            json!([user(json!([block]))]),
            json!([sent("x", false), point]),
        ),
        (
            "raw tool result",
            json!([answered("t1", json!([block]))]),
            json!([result]),
        ),
        (
            "tool message",
            json!([tool_message("t1", json!([block]))]),
            json!([result, point]),
        ),
    ];
    for (name, messages, want) in rows {
        assert_eq!(converse_messages(messages)[0]["content"], want, "{name}");
    }
}

/// History grows at its end, and what was sent for an earlier turn never
/// changes when a later one arrives, whatever form the later one takes.
#[test]
fn the_messages_of_a_turn_open_those_of_the_next() {
    let failed = user(json!([{"type": "tool_result", "tool_use_id": "t4",
        "is_error": true, "content": [citing("failed")]}]));
    let turns = [
        vec![
            user(json!("ask")),
            call("t1"),
            answered("t1", json!([citing("first")])),
        ],
        vec![call("t2"), answered("t2", json!([plain_found("other")]))],
        vec![
            call("t3"),
            answered("t3", json!([citing("m"), {"type": "text", "text": "t"}])),
        ],
        vec![call("t4"), failed],
        vec![call("t5"), answered("t5", json!([citing("last")]))],
    ];
    let mut history = Vec::new();
    let mut before: Vec<Value> = Vec::new();
    for (n, turn) in turns.into_iter().enumerate() {
        history.extend(turn);
        let body = converse_messages(json!(history));
        let now = body.as_array().expect("messages").clone();
        assert!(now.len() > before.len(), "turn {}: the history grew", n + 1);
        assert_eq!(now[..before.len()], before[..], "turn {}", n + 1);
        before = now;
    }
    let converted = json!(before).to_string().matches("searchResult").count();
    assert_eq!(converted, 2, "the first and the last");
}

/// The router asks before it sends whether a body would hold a search result it
/// could send as data. The answer is the built body's, on Converse alone.
#[test]
fn the_question_the_router_asks_agrees_with_the_built_body() {
    use routectl_core::wire_check::EgressKind;
    let (on, off) = (citing("on"), plain_found("off"));
    let mut incomplete = plain_found("x");
    incomplete["title"] = json!("");
    let text = json!({"type": "text", "text": "t"});
    let rows = [
        ("none", json!([user(json!("hi"))]), false),
        ("raw", json!([answered("t1", json!([on]))]), true),
        ("parts", json!([tool_message("t1", json!([on]))]), true),
        ("mixed", json!([answered("t1", json!([on, text]))]), false),
        (
            "one of two",
            json!([
                answered("t1", json!([on, off])),
                answered("t2", json!([off]))
            ]),
            true,
        ),
        (
            "incomplete",
            json!([answered("t1", json!([incomplete]))]),
            false,
        ),
        (
            "a message block too",
            json!([answered("t1", json!([on])), user(json!([on]))]),
            false,
        ),
        (
            "an incomplete message block too",
            json!([user(json!([incomplete])), answered("t1", json!([on]))]),
            false,
        ),
    ];
    for (name, messages, want) in rows {
        let results = json!(results_sent(messages.clone())).to_string();
        let in_result = results.contains("searchResult");
        let body = converse_messages(messages.clone()).to_string();
        let all =
            body.matches("searchResult\"").count() + body.matches("search_result\":{").count();
        let in_message = all > results.matches("searchResult\"").count();
        let ask = |egress, as_json| {
            let mut req = routectl_core::ChatRequest {
                messages: parsed(messages.clone()).into(),
                ..Default::default()
            };
            req.routectl_internal.egress = Some(egress);
            req.routectl_internal.search_results_as_json = as_json;
            crate::converse_can_send_search_results_as_json(&req)
        };
        let asked = ask(EgressKind::BedrockConverse, false);
        assert_eq!(asked, want, "{name}");
        assert_eq!(asked, in_result && !in_message, "{name}: {body}");
        assert!(!ask(EgressKind::BedrockConverse, true), "{name}: as data");
        assert!(!ask(EgressKind::BedrockInvoke, false), "{name}: Invoke");
    }
}
