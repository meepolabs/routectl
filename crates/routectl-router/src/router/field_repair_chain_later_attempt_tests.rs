// The body each later attempt of one request sends, for a request carrying a
// system prompt, tools, a signed thinking turn, a tool pair and cache markers:
// a retry repeats the first body, a repair changes the refused fields alone,
// and a fallback target gets the client's request, not the body the first
// target was repaired to.
// An `include!`d FRAGMENT of `field_repair_chain_tests.rs`, inside its
// `repair_chain` module, sharing its seats, rejections and requests.

#[derive(Debug, Clone, Copy)]
enum Surface {
    Whole,
    Streamed,
}

const SURFACES: [Surface; 2] = [Surface::Whole, Surface::Streamed];

async fn serve(router: &Router, req: ChatRequest, surface: Surface, label: &str) {
    let failed = match surface {
        Surface::Whole => router.complete(req).await.err(),
        Surface::Streamed => router.stream(req).await.err(),
    };
    assert!(failed.is_none(), "{label}: {failed:?}");
}

/// `req` with the content a long tool conversation carries. The tool result
/// is indented JSON after the last marker, so dispatch compacts it.
fn with_tool_history(mut req: ChatRequest) -> ChatRequest {
    let marker = json!({"type": "ephemeral"});
    req.system = serde_json::from_value(json!([
        {"type": "text", "text": "Answer briefly."},
        {"type": "text", "text": "Cite the file.", "cache_control": marker},
    ]))
    .expect("system blocks");
    req.tools = serde_json::from_value(json!([
        {"name": "search", "description": "Find text", "input_schema": {"type": "object"}},
        {"name": "read", "input_schema": {"type": "object"}, "cache_control": marker},
    ]))
    .expect("tools");
    req.tool_choice = Some(json!({"type": "auto"}));
    let turns: Vec<Message> = serde_json::from_value(json!([
        {"role": "user", "content": [
            {"type": "text", "text": "Where is it?", "cache_control": marker},
        ]},
        {"role": "assistant", "content": [
            {"type": "thinking", "thinking": "Search first.", "signature": "EgVzaWcxMQ=="},
            {"type": "tool_use", "id": "toolu_A", "name": "search", "input": {"q": "x"}},
            {"type": "tool_use", "id": "toolu_B", "name": "read", "input": {}},
        ]},
        {"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "toolu_A", "content": "{\n  \"rows\": [1, 2]\n}"},
            {"type": "tool_result", "tool_use_id": "toolu_B", "content": "empty"},
            {"type": "text", "text": "Go on."},
        ]},
    ]))
    .expect("turns");
    req.messages = turns.into();
    req.routectl_internal.ingress_wire = None;
    req
}

/// The Messages body of [`with_tool_history`] over a disabled-thinking
/// request.
fn tool_history_messages_body(max_tokens: u32) -> serde_json::Value {
    let marker = json!({"type": "ephemeral"});
    json!({
        "model": "upstream",
        "max_tokens": max_tokens,
        "thinking": {"type": "disabled"},
        "system": [
            {"type": "text", "text": "Answer briefly."},
            {"type": "text", "text": "Cite the file.", "cache_control": marker},
        ],
        "tools": [
            {"name": "search", "description": "Find text", "input_schema": {"type": "object"}},
            {"name": "read", "input_schema": {"type": "object"}, "cache_control": marker},
        ],
        "tool_choice": {"type": "auto"},
        "messages": [
            {"role": "user", "content": [
                {"type": "text", "text": "Where is it?", "cache_control": marker},
            ]},
            {"role": "assistant", "content": [
                {"type": "thinking", "thinking": "Search first.", "signature": "EgVzaWcxMQ=="},
                {"type": "tool_use", "id": "toolu_A", "name": "search", "input": {"q": "x"}},
                {"type": "tool_use", "id": "toolu_B", "name": "read", "input": {}},
            ]},
            {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "toolu_A", "content": "{\"rows\":[1,2]}"},
                {"type": "tool_result", "tool_use_id": "toolu_B", "content": "empty"},
                {"type": "text", "text": "Go on."},
            ]},
        ],
    })
}

/// `body` with each of `fields` set.
fn with_fields(
    mut body: serde_json::Value,
    fields: &[(&str, serde_json::Value)],
) -> serde_json::Value {
    for (name, value) in fields {
        body[*name] = value.clone();
    }
    body
}

#[tokio::test]
async fn a_second_repair_changes_only_the_refused_fields() {
    for surface in SURFACES {
        let label = format!("{surface:?}");
        let seat = ChainSeat::new(Egress::Anthropic, two_key);
        let router = anthropic_router(&seat, ONE_ATTEMPT);

        serve(&router, with_tool_history(two_key_req()), surface, &label).await;

        let sent = tool_history_messages_body(SENT_MAX_TOKENS);
        let adaptive = with_fields(
            sent.clone(),
            &[
                ("thinking", json!({"type": "adaptive"})),
                ("output_config", json!({"effort": "low"})),
            ],
        );
        let clamped = with_fields(adaptive.clone(), &[("max_tokens", json!(MODEL_LIMIT))]);
        assert_eq!(seat.bodies(), [sent, adaptive, clamped], "{label}");
    }
}

fn unauthorized() -> Error {
    Error::upstream(
        "chain-seat",
        401,
        r#"{"error":{"type":"authentication_error","message":"token expired"}}"#,
    )
}

/// One attempt per target leaves the auth refresh as the only way to a second
/// call. A streamed 503 is not retried on its own target, so it has no row.
#[tokio::test]
async fn a_same_target_retry_repeats_the_first_body() {
    let refuse_first: Respond = |_, position| (position == 0).then(unavailable);
    let expire_first: Respond = |_, position| (position == 0).then(unauthorized);
    let rows = [
        ("503", Surface::Whole, THREE_ATTEMPTS, refuse_first),
        ("401 refresh", Surface::Whole, ONE_ATTEMPT, expire_first),
        ("401 refresh", Surface::Streamed, ONE_ATTEMPT, expire_first),
    ];

    for (name, surface, retry, respond) in rows {
        let label = format!("{name} {surface:?}");
        let seat = ChainSeat::new(Egress::Anthropic, respond);
        let router = anthropic_router(&seat, retry);

        let req = with_tool_history(anthropic_req(4096, false));
        serve(&router, req, surface, &label).await;

        let expected = tool_history_messages_body(4096);
        assert_eq!(seat.bodies(), [expected.clone(), expected], "{label}");
    }
}

/// The Chat Completions body of the same request, which has no carrier for
/// cache markers or disabled thinking.
fn tool_history_chat_body(max_tokens: u32) -> serde_json::Value {
    let call = |id: &str, name: &str, arguments: &str| {
        json!({"id": id, "type": "function",
               "function": {"name": name, "arguments": arguments}})
    };
    json!({
        "model": UNPROFILED_MODEL,
        "max_tokens": max_tokens,
        "tools": [
            {"type": "function", "function": {
                "name": "search", "description": "Find text", "parameters": {"type": "object"}}},
            {"type": "function", "function": {
                "name": "read", "parameters": {"type": "object"}}},
        ],
        "tool_choice": "auto",
        "messages": [
            {"role": "system", "content": "Answer briefly.\nCite the file."},
            {"role": "user", "content": [{"type": "text", "text": "Where is it?"}]},
            {"role": "assistant", "content": null,
             "reasoning_details": [{
                 "type": "reasoning.text", "format": "anthropic-claude-v1", "index": 0,
                 "text": "Search first.", "signature": "EgVzaWcxMQ=="}],
             "tool_calls": [
                 call("toolu_A", "search", "{\"q\":\"x\"}"),
                 call("toolu_B", "read", "{}")]},
            {"role": "tool", "tool_call_id": "toolu_A", "content": "{\"rows\":[1,2]}"},
            {"role": "tool", "tool_call_id": "toolu_B", "content": "empty"},
            {"role": "user", "content": "Go on."},
        ],
    })
}

/// The first target is repaired, then fails; the second target speaks the
/// other format and still gets every value the repairs changed or dropped.
#[tokio::test]
async fn a_fallback_to_another_format_after_repairs_sends_the_clients_request() {
    let temperature = [("temperature", json!(0.5))];
    let messages = with_fields(tool_history_messages_body(SENT_MAX_TOKENS), &temperature);
    let chat = with_fields(tool_history_chat_body(SENT_MAX_TOKENS), &temperature);
    let two_key_then_down: Respond =
        |body, position| two_key(body, position).or_else(|| Some(unavailable()));
    let temperature_then_down: Respond =
        |body, _| refuse_first_of(&["temperature"], body).or_else(|| Some(unavailable()));
    let to_chat = (
        (ANTHROPIC_API_TOML, Egress::Anthropic, two_key_then_down),
        (OPENAI_COMPAT_TOML, Egress::OpenAiCompat),
        with_fields(
            messages.clone(),
            &[
                ("thinking", json!({"type": "adaptive"})),
                ("output_config", json!({"effort": "low"})),
                ("max_tokens", json!(MODEL_LIMIT)),
                // Thinking accepts no other temperature.
                ("temperature", json!(1.0)),
            ],
        ),
        // The Messages client turned thinking off, which this format states.
        with_fields(chat, &[("reasoning_effort", json!("none"))]),
    );
    let to_messages = (
        (
            OPENAI_COMPAT_TOML,
            Egress::OpenAiCompat,
            temperature_then_down,
        ),
        (ANTHROPIC_API_TOML, Egress::Anthropic),
        with_fields(
            tool_history_chat_body(SENT_MAX_TOKENS),
            &[("reasoning_effort", json!("none"))],
        ),
        messages,
    );

    for (first, second, repaired, expected) in [to_chat, to_messages] {
        for surface in SURFACES {
            let label = format!("to {} {surface:?}", second.0);
            let first_seat = ChainSeat::new(first.1, first.2);
            let second_seat = ChainSeat::new(second.1, |_, _| None);
            let router = chain_router(
                &[(first.0, &first_seat), (second.0, &second_seat)],
                ONE_ATTEMPT,
            );
            let mut req = with_tool_history(two_key_req());
            req.temperature = Some(0.5);

            serve(&router, req, surface, &label).await;

            assert_eq!(first_seat.bodies().last(), Some(&repaired), "{label}");
            assert_eq!(
                second_seat.bodies(),
                std::slice::from_ref(&expected),
                "{label}"
            );
        }
    }
}
