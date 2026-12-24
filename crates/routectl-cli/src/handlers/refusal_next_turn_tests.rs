//! What the next upstream receives when a Messages client answers the tool
//! call of a refused reply and sends the turn back. Both requests run through
//! the real `ingress_handle` on one gateway, and the history of the second is
//! the rendered reply of the first. Upstreams are loopback mocks.

use serde_json::{Value, json};

use super::refusal_clients_tests::{
    Ending, TEXT, Upstream, Usage, blocks_beside_a_call, refusal_beside_a_call,
};
use super::stream_refusal_settle_tests::{CLEAN, REFUSAL, responses_wire};
use crate::handlers::reply_block_order_e2e_tests::Session;
use crate::handlers::reply_content_e2e_tests::{chat_whole, messages_reply};
use crate::handlers::zero_detection_tests::{anthropic_complete, sse_response};

/// The turns after the user's first one, as `target`'s upstream received them.
async fn history_sent_to(session: &Session, target: &str) -> Value {
    let wire = session.upstream_body(target).await;
    let turns = wire.get("messages").or_else(|| wire.get("input"));
    let turns = turns.and_then(Value::as_array).expect("the turns");
    json!(turns[1..])
}

/// A client that runs the call a refused reply ends on and answers it gives
/// every upstream kind the refusal text and the call paired with its result.
#[tokio::test]
async fn an_answered_call_beside_a_refusal_is_paired_on_every_next_upstream() {
    for (refusing, upstream) in [
        ("refusing-chat", Upstream::Chat),
        ("refusing-responses", Upstream::Responses),
    ] {
        for streamed in [false, true] {
            // Arrange
            let name = format!("{upstream:?}, streamed {streamed}");
            let plain = json!({"role": "assistant", "content": "ok"});
            let refused =
                refusal_beside_a_call(upstream, Ending::Stop, Usage::WithTheFinish, streamed);
            let session = Session::with([
                (refusing, refused),
                ("anthropic-api", anthropic_complete()),
                ("chat", chat_whole(plain, "stop")),
                ("responses", sse_response(responses_wire(CLEAN))),
            ])
            .await;
            let ask = json!({"role": "user", "content": "hi"});
            let first = session.client_bytes(refusing, json!([ask]), streamed).await;
            let (blocks, stop, _) = messages_reply(&first, streamed);
            assert_eq!(stop, "tool_use", "{name}");
            let call = blocks.iter().find(|block| block["type"] == "tool_use");
            let answered = call.expect("a call to run")["id"].clone();
            let result = json!({"type": "tool_result", "tool_use_id": answered, "content": "19 C"});
            let history = json!([
                ask,
                {"role": "assistant", "content": blocks},
                {"role": "user", "content": [result]},
            ]);

            // Act
            for target in ["anthropic-api", "chat", "responses"] {
                session.reply(target, history.clone()).await;
            }

            // Assert
            assert_eq!(
                history_sent_to(&session, "anthropic-api").await,
                json!([
                    {"role": "assistant", "content": blocks_beside_a_call()},
                    {"role": "user", "content": [result]},
                ]),
                "{name}, to Anthropic"
            );
            assert_eq!(
                history_sent_to(&session, "chat").await,
                json!([
                    {"role": "assistant", "content": [
                        {"type": "text", "text": TEXT}, {"type": "text", "text": REFUSAL}],
                     "tool_calls": [{"id": "call_1", "type": "function",
                                     "function": {"name": "look", "arguments": r#"{"q":1}"#}}]},
                    {"role": "tool", "tool_call_id": "call_1", "content": "19 C"},
                ]),
                "{name}, to Chat"
            );
            assert_eq!(
                history_sent_to(&session, "responses").await,
                json!([
                    {"type": "message", "role": "assistant", "content": [
                        {"type": "output_text", "text": TEXT},
                        {"type": "output_text", "text": REFUSAL}]},
                    {"type": "function_call", "call_id": "call_1", "name": "look",
                     "arguments": r#"{"q":1}"#},
                    {"type": "function_call_output", "call_id": "call_1", "output": "19 C"},
                ]),
                "{name}, to Responses"
            );
        }
    }
}
