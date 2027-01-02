//! What the upstream receives of a conversation that holds parallel tool
//! calls, their results and thinking, through the real `ingress_handle`.
//! Every case compares the whole conversation in the final upstream body.
//! Upstreams are loopback mocks; no test leaves the host.

use serde_json::{Value, json};

use super::system_turn_placement_e2e_tests::{ALIAS, Egress, Ingress, upstream_body};

const ASK: &str = "compare the two cities";
const PLAN: &str = "checking both";
const MORE: &str = "and in kelvin";
const PARIS: &str = "{\"city\":\"Paris\"}";
const OSLO: &str = "{\"city\":\"Oslo\"}";

/// A Messages history with two calls, answered in reverse order beside
/// trailing user text; `failed` marks the first result as an error.
fn messages_history(failed: bool) -> Value {
    let mut oslo = json!({"type": "tool_result", "tool_use_id": "call_b", "content": "4 C"});
    if failed {
        oslo["is_error"] = json!(true);
    }
    json!([
        {"role": "user", "content": ASK},
        {"role": "assistant", "content": [
            {"type": "text", "text": PLAN},
            {"type": "tool_use", "id": "call_a", "name": "weather", "input": {"city": "Paris"}},
            {"type": "tool_use", "id": "call_b", "name": "forecast", "input": {"city": "Oslo"}}]},
        {"role": "user", "content": [
            oslo,
            {"type": "tool_result", "tool_use_id": "call_a", "content": "19 C"},
            {"type": "text", "text": MORE}]},
    ])
}

/// The same history as a Chat client sends it, the Oslo result reading
/// `oslo`.
fn chat_history(oslo: &str) -> Value {
    json!([
        {"role": "user", "content": ASK},
        {"role": "assistant", "content": PLAN, "tool_calls": [
            {"id": "call_a", "type": "function",
             "function": {"name": "weather", "arguments": PARIS}},
            {"id": "call_b", "type": "function",
             "function": {"name": "forecast", "arguments": OSLO}}]},
        {"role": "tool", "tool_call_id": "call_b", "content": oslo},
        {"role": "tool", "tool_call_id": "call_a", "content": "19 C"},
        {"role": "user", "content": MORE},
    ])
}

/// The same history as Responses input items.
fn responses_history() -> Value {
    let message = |role: &str, kind: &str, text: &str| {
        json!({"type": "message", "role": role,
               "content": [{"type": kind, "text": text}]})
    };
    json!([
        message("user", "input_text", ASK),
        message("assistant", "output_text", PLAN),
        {"type": "function_call", "call_id": "call_a", "name": "weather", "arguments": PARIS},
        {"type": "function_call", "call_id": "call_b", "name": "forecast", "arguments": OSLO},
        {"type": "function_call_output", "call_id": "call_b", "output": "4 C"},
        {"type": "function_call_output", "call_id": "call_a", "output": "19 C"},
        message("user", "input_text", MORE),
    ])
}

/// The history on the Messages API from a client that sends each result and
/// the trailing text as turns of their own: the results share one user turn.
fn messages_history_with_text_in_its_own_turn() -> Value {
    let mut history = messages_history(false);
    history[2]["content"]
        .as_array_mut()
        .expect("result turn")
        .pop();
    history
        .as_array_mut()
        .expect("history")
        .push(json!({"role": "user", "content": MORE}));
    history
}

fn body(ingress: Ingress, history: &Value) -> Value {
    match ingress {
        Ingress::Anthropic | Ingress::Chat => {
            json!({"model": ALIAS, "max_tokens": 64, "messages": history})
        }
        Ingress::Responses => json!({"model": ALIAS, "max_output_tokens": 64, "input": history}),
    }
}

/// The conversation in an upstream body of `egress`'s dialect.
fn conversation(egress: Egress, wire: &Value) -> &Value {
    match egress {
        Egress::AnthropicApi | Egress::OpenAiCompat => &wire["messages"],
        Egress::OpenAiResponses | Egress::ChatgptOauthResponses => &wire["input"],
    }
}

/// Both calls keep their id, name, arguments and order; both results keep
/// their id, content and the order they were sent in; the text beside each
/// survives.
#[tokio::test]
async fn parallel_calls_and_their_results_reach_every_upstream_whole_and_in_order() {
    let from_messages = messages_history(false);
    let from_chat = chat_history("4 C");
    let from_responses = responses_history();
    let separate_turns = messages_history_with_text_in_its_own_turn();
    let rows = [
        (Ingress::Anthropic, Egress::AnthropicApi, &from_messages),
        (Ingress::Anthropic, Egress::OpenAiCompat, &from_chat),
        (Ingress::Anthropic, Egress::OpenAiResponses, &from_responses),
        (Ingress::Chat, Egress::AnthropicApi, &separate_turns),
        (Ingress::Chat, Egress::OpenAiCompat, &from_chat),
        (Ingress::Chat, Egress::OpenAiResponses, &from_responses),
        (Ingress::Responses, Egress::AnthropicApi, &separate_turns),
        (Ingress::Responses, Egress::OpenAiCompat, &from_chat),
        (Ingress::Responses, Egress::OpenAiResponses, &from_responses),
    ];
    for (ingress, egress, expected) in rows {
        // Arrange
        let sent = match ingress {
            Ingress::Anthropic => &from_messages,
            Ingress::Chat => &from_chat,
            Ingress::Responses => &from_responses,
        };

        // Act
        let wire = upstream_body(ingress, egress, &body(ingress, sent)).await;

        // Assert
        assert_eq!(
            conversation(egress, &wire),
            expected,
            "{ingress:?} -> {egress:?}"
        );
    }
}

/// A failed result keeps its error flag on the Messages API and says so in
/// its text on Chat Completions and the Responses API, which have no flag;
/// the result beside it that succeeded gains neither.
#[tokio::test]
async fn a_failed_result_stays_marked_beside_one_that_succeeded() {
    let failed = messages_history(true);
    let mut responses = responses_history();
    responses[4]["output"] = json!("Error: 4 C");
    let rows = [
        (Egress::AnthropicApi, failed.clone()),
        (Egress::OpenAiCompat, chat_history("Error: 4 C")),
        (Egress::OpenAiResponses, responses.clone()),
        (Egress::ChatgptOauthResponses, responses),
    ];
    for (egress, expected) in rows {
        // Act
        let wire = upstream_body(
            Ingress::Anthropic,
            egress,
            &body(Ingress::Anthropic, &failed),
        )
        .await;

        // Assert
        assert_eq!(conversation(egress, &wire), &expected, "{egress:?}");
    }
}

/// Text between two calls: the Messages API keeps it at its position; a Chat
/// message holds text and calls in separate members, so both texts are parts
/// of `content` and the calls keep their order.
#[tokio::test]
async fn text_between_two_calls_reaches_the_messages_and_chat_upstreams() {
    // Arrange
    let mut sent = messages_history(false);
    sent[1]["content"]
        .as_array_mut()
        .expect("assistant blocks")
        .insert(2, json!({"type": "text", "text": "now the other"}));
    let mut chat = chat_history("4 C");
    chat[1]["content"] = json!([{"type": "text", "text": PLAN},
        {"type": "text", "text": "now the other"}]);
    let rows = [(Egress::AnthropicApi, &sent), (Egress::OpenAiCompat, &chat)];
    for (egress, expected) in rows {
        // Act
        let wire =
            upstream_body(Ingress::Anthropic, egress, &body(Ingress::Anthropic, &sent)).await;

        // Assert
        assert_eq!(conversation(egress, &wire), expected, "{egress:?}");
    }
}

/// Base64 whose first decoded byte is 0x12: the shape of a signature the
/// Messages API minted, which is the only kind it accepts back.
const SIGNATURE: &str = "EjRWeA==";

/// Signed and redacted thinking around two calls returns to the Messages
/// API unchanged and in place. A thinking block without a signature is
/// removed, since that API refuses it.
#[tokio::test]
async fn signed_and_redacted_thinking_around_two_calls_returns_to_the_messages_api() {
    // Arrange
    let blocks = json!([
        {"type": "thinking", "thinking": "compare them", "signature": SIGNATURE},
        {"type": "redacted_thinking", "data": "b3BhcXVlLTE="},
        {"type": "text", "text": PLAN},
        {"type": "tool_use", "id": "call_a", "name": "weather", "input": {"city": "Paris"}},
        {"type": "thinking", "thinking": "unsigned aside"},
        {"type": "thinking", "thinking": "now Oslo", "signature": SIGNATURE},
        {"type": "redacted_thinking", "data": "b3BhcXVlLTI="},
        {"type": "tool_use", "id": "call_b", "name": "forecast", "input": {"city": "Oslo"}},
    ]);
    let mut sent = messages_history(false);
    sent[1]["content"] = blocks;
    let mut expected = sent.clone();
    expected[1]["content"]
        .as_array_mut()
        .expect("assistant blocks")
        .remove(4);
    let mut request = body(Ingress::Anthropic, &sent);
    request["max_tokens"] = json!(4096);
    request["thinking"] = json!({"type": "enabled", "budget_tokens": 1024});

    // Act
    let wire = upstream_body(Ingress::Anthropic, Egress::AnthropicApi, &request).await;

    // Assert
    assert_eq!(wire["messages"], expected);
}
