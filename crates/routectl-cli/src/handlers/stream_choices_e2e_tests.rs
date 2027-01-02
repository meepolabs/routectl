//! Which choice a streamed client is shown when the upstream answers with
//! several: a client whose format holds one answer gets one, a Chat client
//! gets them all. Every request runs through the real `ingress_handle` to
//! client bytes, the usage row and the fallback chain.

use routectl_core::{ChatChunk, ChunkDelta, OpaqueSseEvent, ReasoningDetail, Role};
use serde_json::{Value, json};

use super::refusal_reply_e2e_tests::{
    exchange, on_choice, refusal_delta, shown, text_delta, usage_chunk,
};
use super::reply_content_e2e_tests::{messages_reply, received, request, responses_reply};
use super::zero_detection_tests::{
    Ingress, case, chat_provider, event_payloads, sse, sse_response,
};
use crate::ingress::shown_choice::{has_content, has_opaque_content};

const ONE_ANSWER: [Ingress; 2] = [Ingress::Anthropic, Ingress::Responses];

fn says(index: u32, text: &str) -> ChatChunk {
    on_choice(index, text_delta(text))
}

fn refuses(index: u32, text: &str) -> ChatChunk {
    on_choice(index, refusal_delta(text))
}

fn opens(index: u32) -> ChatChunk {
    let role = Some(Role::Assistant);
    on_choice(
        index,
        ChunkDelta {
            role,
            ..ChunkDelta::default()
        },
    )
}

fn ends(index: u32, reason: &str) -> ChatChunk {
    let mut chunk = on_choice(index, ChunkDelta::default());
    chunk.choices[0].finish_reason = Some(reason.into());
    chunk
}

/// The choices of `chunks`, in order, in one chunk.
fn together(chunks: impl IntoIterator<Item = ChatChunk>) -> ChatChunk {
    let mut whole = ChatChunk::default();
    for chunk in chunks {
        whole.choices.extend(chunk.choices);
        whole.usage = whole.usage.or(chunk.usage);
    }
    whole
}

fn with_usage(mut chunk: ChatChunk) -> ChatChunk {
    chunk.usage = usage_chunk().usage;
    chunk
}

/// How a one-answer client was told the reply ended.
fn ending(client: Ingress, body: &[u8]) -> Value {
    match client {
        Ingress::Anthropic => messages_reply(body, true).1,
        _ => responses_reply(body, true).1,
    }
}

struct Row {
    name: &'static str,
    chunks: Vec<ChatChunk>,
    shown: &'static str,
    /// Finish reason of the shown choice, which the usage row records.
    finish: Option<&'static str>,
    /// The Messages stop reason and the Responses status.
    told: [Value; 2],
}

fn row(
    name: &'static str,
    chunks: Vec<ChatChunk>,
    shown: &'static str,
    finish: Option<&'static str>,
) -> Row {
    let (stop_reason, status) = match finish {
        Some("stop") => (json!("end_turn"), "completed"),
        Some("length") => (json!("max_tokens"), "incomplete"),
        _ => (Value::Null, "completed"),
    };
    Row {
        name,
        chunks,
        shown,
        finish,
        told: [stop_reason, json!(status)],
    }
}

fn rows() -> Vec<Row> {
    let refused = Row {
        told: [json!("refusal"), json!("completed")],
        ..row(
            "choice 0 empty, choice 1 refuses",
            vec![
                opens(0),
                refuses(1, "No."),
                ends(0, "stop"),
                ends(1, "stop"),
                usage_chunk(),
            ],
            "No.",
            Some("stop"),
        )
    };
    vec![
        row(
            "one choice per chunk",
            vec![
                says(0, "Yes"),
                says(1, "No"),
                says(0, " sir"),
                says(1, " way"),
                ends(1, "length"),
                ends(0, "stop"),
                usage_chunk(),
            ],
            "Yes sir",
            Some("stop"),
        ),
        row(
            "a later choice finishes last",
            vec![
                says(0, "Yes"),
                says(1, "No"),
                ends(0, "stop"),
                ends(1, "length"),
                usage_chunk(),
            ],
            "Yes",
            Some("stop"),
        ),
        row(
            "a later choice starts first",
            vec![
                says(1, "No"),
                says(0, "Yes"),
                ends(1, "length"),
                ends(0, "stop"),
                usage_chunk(),
            ],
            "Yes",
            Some("stop"),
        ),
        row(
            "one chunk lists choice 1 first",
            vec![
                together([says(1, "No"), says(0, "Yes")]),
                together([ends(1, "length"), ends(0, "stop")]),
                usage_chunk(),
            ],
            "Yes",
            Some("stop"),
        ),
        row(
            "usage with each finish",
            vec![
                says(0, "Yes"),
                says(1, "No"),
                with_usage(ends(1, "length")),
                with_usage(ends(0, "stop")),
            ],
            "Yes",
            Some("stop"),
        ),
        row(
            "the shown choice finishes twice",
            vec![
                says(0, "Yes"),
                says(1, "No"),
                ends(0, "stop"),
                ends(1, "stop"),
                ends(0, "length"),
                usage_chunk(),
            ],
            "Yes",
            Some("stop"),
        ),
        row(
            "it finishes once before another choice starts, then again",
            vec![
                says(0, "Yes"),
                ends(0, "stop"),
                says(1, "No"),
                ends(0, "length"),
                usage_chunk(),
            ],
            "Yes",
            Some("stop"),
        ),
        row(
            "the shown choice never finishes",
            vec![
                says(0, "Yes"),
                says(1, "No"),
                ends(1, "length"),
                usage_chunk(),
            ],
            "Yes",
            None,
        ),
        row(
            "choice 0 empty, choice 1 has text",
            vec![
                opens(0),
                says(1, "No"),
                with_usage(ends(0, "length")),
                says(1, " way"),
                ends(1, "stop"),
                usage_chunk(),
            ],
            "No way",
            Some("stop"),
        ),
        refused,
        row(
            "choice 0 empty beside the text of choice 1",
            vec![
                together([opens(0), says(1, "No")]),
                together([ends(0, "length"), ends(1, "stop")]),
                usage_chunk(),
            ],
            "No",
            Some("stop"),
        ),
        row(
            "a later choice goes on after the message closed",
            vec![
                says(0, "Yes"),
                with_usage(ends(0, "stop")),
                says(1, "No"),
                ends(1, "length"),
            ],
            "Yes",
            Some("stop"),
        ),
        row(
            "choice 0 finishes empty before any content",
            vec![
                ends(0, "length"),
                says(2, "Two"),
                says(1, "One"),
                ends(2, "stop"),
                usage_chunk(),
            ],
            "Two",
            Some("stop"),
        ),
        row(
            "choice 0 finishes empty after two others spoke",
            vec![
                says(2, "Two"),
                says(1, "One"),
                ends(0, "length"),
                says(2, "!"),
                ends(1, "stop"),
                usage_chunk(),
            ],
            "One",
            Some("stop"),
        ),
        row(
            "no choice 0",
            vec![
                says(2, "Two"),
                says(1, "One"),
                ends(1, "stop"),
                ends(2, "length"),
                usage_chunk(),
            ],
            "One",
            Some("stop"),
        ),
        row(
            "no choice 0 and nothing finishes",
            vec![says(1, "One"), usage_chunk()],
            "One",
            None,
        ),
    ]
}

/// A Messages or Responses client is shown one choice of the reply: choice 0
/// when it has content, else the lowest index that has some when choice 0 or
/// the stream ends, else the first to send any after that. Its finish reason
/// is the one the client and the usage row get, beside the usage as sent.
#[tokio::test]
async fn a_one_answer_client_is_shown_one_choice_of_a_stream() {
    for client in ONE_ANSWER {
        for row in rows() {
            // Act
            let got = exchange(client, row.chunks, false).await;

            // Assert
            let name = format!("{client:?}, {}", row.name);
            assert_eq!(shown(client, &got.body), row.shown, "{name}");
            let [stop_reason, status] = row.told;
            let told = if client == Ingress::Anthropic {
                stop_reason
            } else {
                status
            };
            assert_eq!(ending(client, &got.body), told, "{name}");
            let usage = match client {
                Ingress::Anthropic => messages_reply(&got.body, true).2,
                _ => responses_reply(&got.body, true).2,
            };
            assert_eq!(
                (&usage["input_tokens"], &usage["output_tokens"]),
                (&json!(3), &json!(1)),
                "{name}"
            );
            let figures = (row.finish.map(str::to_owned), Some(3), Some(1));
            assert_eq!(got.figures, figures, "{name}");
            assert_eq!((got.primary_calls, got.fallback_calls), (2, 0), "{name}");
        }
    }
}

/// A Chat client gets every choice as the upstream sent it, and its usage
/// row keeps the finish reason that came last.
#[tokio::test]
async fn a_chat_client_is_shown_every_choice_of_a_stream() {
    for row in rows() {
        // Arrange
        let choices = |chunk: &ChatChunk| serde_json::to_value(&chunk.choices).expect("choices");
        let sent: Vec<Value> = row.chunks.iter().map(choices).collect();
        let last_finish = row.chunks.iter().rev().find_map(|chunk| {
            let mut last_first = chunk.choices.iter().rev();
            last_first.find_map(|choice| choice.finish_reason.clone())
        });

        // Act
        let got = exchange(Ingress::Chat, row.chunks, false).await;

        // Assert
        let received: Vec<Value> = event_payloads(&got.body)
            .iter()
            .map(|event| event["choices"].clone())
            .collect();
        assert_eq!(received, sent, "{}", row.name);
        assert_eq!(got.figures.0, last_finish, "{}", row.name);
    }
}

/// An upstream error while no choice is picked yet leaves the client with
/// the text of the lowest choice that has any, then the error.
#[tokio::test]
async fn an_upstream_error_before_the_pick_follows_the_held_text() {
    for client in ONE_ANSWER {
        // Arrange
        let chunks = vec![says(2, "Two"), says(1, "One"), ends(1, "stop")];

        // Act
        let got = exchange(client, chunks, true).await;

        // Assert
        assert_eq!(shown(client, &got.body), "One", "{client:?}");
        let events = event_payloads(&got.body);
        let last = events.last().expect("events");
        let expected = match client {
            Ingress::Anthropic => "error",
            _ => "response.failed",
        };
        assert_eq!(last["type"], expected, "{client:?}: {events:?}");
        let is_clean = |event: &Value| {
            event["delta"]["stop_reason"].is_string()
                || event["type"] == "message_stop"
                || event["type"] == "response.completed"
        };
        assert!(!events.iter().any(is_clean), "{client:?}: {events:?}");
        assert_eq!(got.recorded[0].1, "upstream_error", "{client:?}");
    }
}

/// A single choice that finishes twice tells the client the first reason,
/// and the usage row records the last.
#[tokio::test]
async fn a_second_finish_of_a_single_choice_changes_only_the_row() {
    for client in ONE_ANSWER {
        // Arrange
        let chunks = vec![
            says(0, "Yes"),
            ends(0, "stop"),
            ends(0, "length"),
            usage_chunk(),
        ];

        // Act
        let got = exchange(client, chunks, false).await;

        // Assert
        let expected = match client {
            Ingress::Anthropic => "end_turn",
            _ => "completed",
        };
        assert_eq!(shown(client, &got.body), "Yes", "{client:?}");
        assert_eq!(ending(client, &got.body), expected, "{client:?}");
        let figures = (Some("length".to_owned()), Some(3), Some(1));
        assert_eq!(got.figures, figures, "{client:?}");
    }
}

/// A reply with no content in any choice is no answer: every client gets the
/// fallback's.
#[tokio::test]
async fn a_stream_without_content_falls_back() {
    let rows = [
        (
            "choice 0 alone",
            vec![opens(0), ends(0, "stop"), usage_chunk()],
        ),
        (
            "usage with the finish",
            vec![opens(0), with_usage(ends(0, "stop"))],
        ),
        (
            "two choices",
            vec![
                opens(0),
                opens(1),
                ends(0, "stop"),
                ends(1, "stop"),
                usage_chunk(),
            ],
        ),
    ];
    for client in [Ingress::Anthropic, Ingress::Chat, Ingress::Responses] {
        for (row, chunks) in &rows {
            // Act
            let got = exchange(client, chunks.clone(), false).await;

            // Assert
            let recorded = ("m2".to_owned(), "ok".to_owned(), 1);
            assert_eq!(got.recorded[0], recorded, "{client:?}, {row}");
            assert_eq!(
                shown(client, &got.body),
                "fallback answer",
                "{client:?}, {row}"
            );
        }
    }
}

/// What makes a choice eligible to be shown is what commits a stream to its
/// provider: a chunk the router falls back from is not content here either.
#[tokio::test]
async fn a_choice_has_content_exactly_when_its_stream_commits() {
    let detail: ReasoningDetail =
        serde_json::from_value(json!({"type": "reasoning.text", "text": "", "index": 0}))
            .expect("a detail");
    let empty = ChunkDelta::default;
    let some = |text: &str| Some(text.to_owned());
    // A new member of the delta stops this from compiling: give it a row.
    let ChunkDelta {
        role: _,
        content: _,
        refusal: _,
        reasoning: _,
        reasoning_details: _,
        tool_calls: _,
    } = empty();
    #[rustfmt::skip]
    let deltas = [
        ("nothing", empty()),
        ("role", ChunkDelta { role: Some(Role::Assistant), ..empty() }),
        ("text", text_delta("hi")),
        ("empty text", text_delta("")),
        ("refusal", refusal_delta("no")),
        ("empty refusal", refusal_delta("")),
        ("reasoning", ChunkDelta { reasoning: some("hm"), ..empty() }),
        ("empty reasoning", ChunkDelta { reasoning: some(""), ..empty() }),
        ("a reasoning detail", ChunkDelta { reasoning_details: vec![detail], ..empty() }),
        ("a call", ChunkDelta { tool_calls: Some(vec![json!({"index": 0})]), ..empty() }),
        ("an empty call list", ChunkDelta { tool_calls: Some(vec![]), ..empty() }),
    ];
    let members = OpaqueSseEvent::KnownEventExtras {
        event_type: "message_start".into(),
        upstream_index: None,
        members: serde_json::Map::new(),
    };
    let block = OpaqueSseEvent::ContentBlockStop { upstream_index: 0 };
    let events = [("event members", members), ("an opaque block", block)];
    let rows = deltas
        .map(|(name, delta)| (name, on_choice(1, delta)))
        .into_iter()
        .chain(events.map(|(name, event)| {
            let opaque_events = vec![event];
            (
                name,
                ChatChunk {
                    opaque_events,
                    ..ChatChunk::default()
                },
            )
        }));
    for (name, chunk) in rows {
        // Act
        let got = exchange(Ingress::Chat, vec![chunk.clone()], false).await;

        // Assert
        let is_content = has_opaque_content(&chunk)
            || chunk
                .choices
                .iter()
                .any(|choice| has_content(&choice.delta));
        assert_eq!(is_content, got.fallback_calls == 0, "{name}");
    }
}

/// A frame of a Chat upstream with one choice. `index` null leaves it out.
fn frame(index: Value, delta: Value, finish: Value) -> (Option<&'static str>, Value) {
    let mut choice = json!({"index": index, "delta": delta, "finish_reason": finish});
    if index.is_null() {
        choice.as_object_mut().expect("choice").remove("index");
    }
    (
        None,
        json!({"id": "c1", "object": "chat.completion.chunk", "created": 1_700_000_000_i64,
               "model": "upstream", "choices": [choice]}),
    )
}

/// From the frames of a Chat upstream: a choice sent with no index is choice
/// 0, so it is shown before one the upstream numbered.
#[tokio::test]
async fn a_choice_with_no_index_is_shown_as_choice_0() {
    for client in ONE_ANSWER {
        // Arrange
        let frames = [
            frame(json!(1), json!({"content": "No"}), Value::Null),
            frame(Value::Null, json!({"content": "Yes"}), Value::Null),
            frame(json!(1), json!({}), json!("length")),
            frame(Value::Null, json!({}), json!("stop")),
        ];
        let upstream = sse_response(sse(&frames, true));
        let body = request(client, true);
        let probe = case("no index", client, body, upstream, chat_provider);

        // Act
        let got = received(&probe).await;

        // Assert
        assert_eq!(shown(client, &got), "Yes", "{client:?}");
        let expected = match client {
            Ingress::Anthropic => "end_turn",
            _ => "completed",
        };
        assert_eq!(ending(client, &got), expected, "{client:?}");
    }
}
