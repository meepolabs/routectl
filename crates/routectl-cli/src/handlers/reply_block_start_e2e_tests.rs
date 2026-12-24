//! What each client receives when a Messages upstream puts content inside
//! `content_block_start` instead of a delta, through the real
//! `ingress_handle`. Upstreams are loopback mocks; no test leaves the host.

use serde_json::{Value, json};

use super::reply_content_e2e_tests::{
    OSLO, PARIS, TEXT, chat_calls, chat_reply, function_call_items, message_item, messages_body,
    messages_frames, messages_reply, received, responses_reply, text_block, tool_use_blocks,
};
use super::reply_lane_content_e2e_tests::MessagesLane;
use super::zero_detection_tests::{Case, Ingress, event_payloads};

const CLIENTS: [Ingress; 3] = [Ingress::Anthropic, Ingress::Chat, Ingress::Responses];

fn block(index: usize, opening: &Value, deltas: &[Value]) -> Vec<Value> {
    let mut frames = vec![json!({"type": "content_block_start", "index": index,
                                 "content_block": opening})];
    frames.extend(
        deltas
            .iter()
            .map(|delta| json!({"type": "content_block_delta", "index": index, "delta": delta})),
    );
    frames.push(json!({"type": "content_block_stop", "index": index}));
    frames
}

fn input_delta(partial_json: &str) -> Value {
    json!({"type": "input_json_delta", "partial_json": partial_json})
}

/// The frames of a message whose block frames are `blocks`.
fn message(blocks: &[Vec<Value>]) -> Vec<Value> {
    let mut frames = messages_frames(&[], ("tool_use", Value::Null));
    let ending = frames.split_off(1);
    frames.extend(blocks.concat());
    frames.extend(ending);
    frames
}

fn stream_case(lane: MessagesLane, client: Ingress, frames: &[Value]) -> Case {
    let whole = messages_body(&[], ("tool_use", Value::Null));
    lane.answering(client, true, &whole, frames)
}

/// `call` with `input` in its block start.
fn call_with(call: &Value, input: Value) -> Value {
    let mut call = call.clone();
    call["input"] = input;
    call
}

/// Two calls around a text, each block's content in its start. Each row
/// gives the deltas that follow the first call's start. A Responses client
/// gets its calls after the text, as it does for deltas.
#[tokio::test]
async fn content_in_the_block_start_reaches_every_client_once() {
    let [paris, oslo] = tool_use_blocks();
    let rows = [
        ("no delta", paris.clone(), vec![]),
        ("only an empty delta", paris.clone(), vec![input_delta("")]),
        (
            "a delta replaces the start input",
            call_with(&paris, json!({"city": "Lyon"})),
            vec![input_delta(""), input_delta(PARIS)],
        ),
    ];
    let (head, tail) = TEXT.split_at(5);
    for lane in MessagesLane::ALL {
        for (row, first_call, deltas) in &rows {
            for client in CLIENTS {
                // Arrange
                let frames = message(&[
                    block(0, first_call, deltas),
                    block(
                        1,
                        &json!({"type": "text", "text": head}),
                        &[json!({"type": "text_delta", "text": tail})],
                    ),
                    block(2, &oslo, &[]),
                ]);

                // Act
                let body = received(&stream_case(lane, client, &frames)).await;

                // Assert
                let row = format!("{client:?}, {lane:?}, {row}");
                match client {
                    Ingress::Anthropic => {
                        let (blocks, stop, _) = messages_reply(&body, true);
                        assert_eq!(
                            (blocks, stop),
                            (
                                vec![paris.clone(), text_block(), oslo.clone()],
                                json!("tool_use")
                            ),
                            "{row}"
                        );
                    }
                    Ingress::Chat => {
                        let reply = chat_reply(&body, true);
                        assert_eq!(
                            (reply.content.as_str(), reply.calls, reply.finish),
                            (TEXT, chat_calls(), json!("tool_calls")),
                            "{row}"
                        );
                    }
                    Ingress::Responses => {
                        let (items, status, _) = responses_reply(&body, true);
                        let [paris, oslo] = function_call_items();
                        assert_eq!(
                            (items, status),
                            (vec![message_item(), paris, oslo], json!("completed")),
                            "{row}"
                        );
                    }
                }
            }
        }
    }
}

/// A Messages client gets the same bytes for content in the block start as
/// for that content in deltas, the start's unmodeled members included.
#[tokio::test]
async fn a_messages_client_reads_start_content_exactly_as_delta_content() {
    let caller = json!({"type": "direct"});
    let call = |input: Value| {
        json!({"type": "tool_use", "id": "call_a", "name": "weather", "input": input,
               "caller": caller})
    };
    let text = |text: &str| json!({"type": "text", "text": text, "zz_future": 1});
    let text_delta = json!({"type": "text_delta", "text": TEXT});
    let in_start = message(&[
        block(0, &call(json!({"city": "Paris"})), &[]),
        block(1, &text(TEXT), &[]),
    ]);
    let in_deltas = message(&[
        block(0, &call(json!({})), &[input_delta(PARIS)]),
        block(1, &text(""), &[text_delta]),
    ]);
    for lane in MessagesLane::ALL {
        // Arrange
        let odd = stream_case(lane, Ingress::Anthropic, &in_start);
        let ordinary = stream_case(lane, Ingress::Anthropic, &in_deltas);

        // Act
        let (odd, ordinary) = (received(&odd).await, received(&ordinary).await);

        // Assert
        let ordinary = String::from_utf8(ordinary).expect("utf-8");
        assert!(ordinary.contains("zz_future"), "{lane:?}: {ordinary}");
        assert_eq!(String::from_utf8(odd).expect("utf-8"), ordinary, "{lane:?}");
    }
}

/// The non-empty tool arguments a stream client was sent, as sent.
fn sent_arguments(client: Ingress, events: &[Value]) -> Vec<&str> {
    events
        .iter()
        .filter_map(|event| match client {
            Ingress::Anthropic => event["delta"]["partial_json"].as_str(),
            Ingress::Chat => {
                event["choices"][0]["delta"]["tool_calls"][0]["function"]["arguments"].as_str()
            }
            Ingress::Responses => (event["type"] == "response.function_call_arguments.delta")
                .then(|| event["delta"].as_str())
                .flatten(),
        })
        .filter(|arguments| !arguments.is_empty())
        .collect()
}

/// Input held for a block that never stops reaches no client. A stream cut
/// there fails; one whose message still ends does not. The same stream cut
/// after the stop shows the input, except to a Responses client, which gets
/// no call before the reply finishes.
#[tokio::test]
async fn held_input_is_not_sent_when_its_block_never_stops() {
    let [_, oslo] = tool_use_blocks();
    let whole = message(&[block(0, &oslo, &[])]);
    let mut unstopped = whole.clone();
    unstopped.remove(2);
    let rows = [
        ("cut before the stop", whole[..2].to_vec(), None, true),
        ("cut after the stop", whole[..3].to_vec(), Some(OSLO), true),
        ("ended without the stop", unstopped, None, false),
    ];
    for lane in MessagesLane::ALL {
        for (row, frames, arguments, fails) in &rows {
            for client in CLIENTS {
                // Arrange
                let probe = stream_case(lane, client, frames);

                // Act
                let events = event_payloads(&received(&probe).await);

                // Assert
                let row = format!("{client:?}, {lane:?}, {row}");
                let expected = arguments.filter(|_| client != Ingress::Responses);
                let sent = sent_arguments(client, &events);
                assert_eq!(sent, expected.as_slice(), "{row}: {events:?}");
                let last = events.last().expect("events");
                let failed = match client {
                    Ingress::Anthropic => last["type"] == "error",
                    Ingress::Chat => last["error"].is_object(),
                    Ingress::Responses => last["type"] == "response.failed",
                };
                assert_eq!(failed, *fails, "{row}: {last}");
            }
        }
    }
}
