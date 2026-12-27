//! A reply settles a re-check of `forced_tool_choice` only when the body the
//! target received carries a choice that forces a call.
//!
//! Every row claims the lapsed refusal and dispatches over the lane's real
//! egress, whole and streamed, and states the choice its body went out with.

use base64::Engine as _;
use futures::StreamExt as _;
use routectl_core::capability::RECHECK_REFUSED;

use super::freeform_routing_tests::{EVERY_LANE, FORCED, flat_freeform_alone};
use super::*;
use crate::capability_matcher::FORCED_TOOL_CHOICE_REJECTION;
use crate::router::DispatchMeta;
use crate::router::class_observe::DispatchSurface;

const EVENT_STREAM: &str = "application/vnd.amazon.eventstream";

struct Row {
    lane: Lane,
    tools: Vec<ToolDef>,
    choice: Value,
    /// The choice in the body, in the lane's own slot; null when it has none.
    wire: Value,
}

impl Row {
    fn name(&self) -> String {
        format!("{:?} {} over {:?}", self.lane, self.choice, self.tools)
    }

    fn request(&self) -> ChatRequest {
        let from = RequestProvenance::ResponsesIngress;
        choosing(request(from, self.tools.clone()), self.choice.clone())
    }
}

const fn row(lane: Lane, tools: Vec<ToolDef>, choice: Value, wire: Value) -> Row {
    Row {
        lane,
        tools,
        choice,
        wire,
    }
}

fn list_of_shell() -> Value {
    json!({"type": "allowed_tools", "mode": "required",
           "tools": [{"type": "function", "name": "shell"}]})
}

/// Turns whose forced choice the body leaves out, sends as `auto`, or sends in
/// another format's spelling, which forces nothing on its own wire.
fn left_out() -> Vec<Row> {
    let shell = || vec![function_tool("shell")];
    let free = || vec![flat_freeform_alone()];
    let bash = || {
        vec![ToolDef::Other(
            json!({"type": "bash_20250124", "name": "bash"}),
        )]
    };
    let absent = || json!({"type": "tool", "name": "absent"});
    let named_bash = || json!({"type": "tool", "name": "bash"});
    let auto = || json!({"mode": "AUTO"});
    let mut rows: Vec<Row> = EVERY_LANE
        .map(|lane| row(lane, free(), json!("any"), Value::Null))
        .into();
    for lane in EVERY_LANE {
        if lane != Lane::Responses {
            rows.push(row(lane, free(), absent(), Value::Null));
        }
    }
    rows.extend([
        row(Lane::Converse, bash(), named_bash(), Value::Null),
        row(Lane::Chat, bash(), named_bash(), Value::Null),
        row(Lane::Invoke, vec![], absent(), Value::Null),
        row(Lane::Gemini, shell(), json!({"type": "any"}), auto()),
        row(
            Lane::Gemini,
            shell(),
            json!({"type": "tool", "name": "shell"}),
            auto(),
        ),
        row(Lane::Chat, shell(), json!({"any": {}}), Value::Null),
        row(Lane::Chat, shell(), json!("any"), json!("any")),
        row(Lane::Responses, shell(), json!({"any": {}}), Value::Null),
    ]);
    for lane in [Lane::Anthropic, Lane::Invoke] {
        for foreign in [
            json!({"any": {}}),
            json!({"tool": {"name": "shell"}}),
            json!({"type": "required"}),
        ] {
            rows.push(row(lane, shell(), foreign.clone(), foreign));
        }
    }
    rows
}

/// Turns whose forced choice the body carries.
fn carried() -> Vec<Row> {
    let shell = || vec![function_tool("shell")];
    let named = || json!({"type": "function", "function": {"name": "shell"}});
    let mut rows = Vec::new();
    for lane in EVERY_LANE {
        let (any, tool) = match lane {
            Lane::Anthropic | Lane::Invoke => (
                json!({"type": "any"}),
                json!({"type": "tool", "name": "shell"}),
            ),
            Lane::Converse | Lane::ConverseOther => {
                (json!({"any": {}}), json!({"tool": {"name": "shell"}}))
            }
            Lane::Chat => (json!("required"), named()),
            Lane::Gemini => (
                json!({"mode": "ANY"}),
                json!({"mode": "ANY", "allowedFunctionNames": ["shell"]}),
            ),
            Lane::Responses | Lane::ResponsesMantle => (
                json!("required"),
                json!({"type": "function", "name": "shell"}),
            ),
        };
        if lane != Lane::Responses {
            rows.push(row(lane, shell(), list_of_shell(), tool.clone()));
        }
        rows.push(row(lane, shell(), json!("required"), any));
        rows.push(row(lane, shell(), named(), tool));
    }
    rows.push(row(
        Lane::Responses,
        vec![flat_freeform_alone()],
        json!({"type": "tool", "name": "absent"}),
        json!({"type": "function", "name": "absent"}),
    ));
    rows
}

/// The rejection of a forced choice as the lane's matcher reads it, or `None`
/// for a lane whose matcher reads none.
pub(super) fn refusal(lane: Lane) -> Option<ResponseTemplate> {
    let refused = ResponseTemplate::new(400);
    match lane {
        Lane::Anthropic => Some(refused.set_body_json(json!({
            "type": "error",
            "error": {"type": "invalid_request_error",
                      "message": FORCED_TOOL_CHOICE_REJECTION}}))),
        Lane::Invoke | Lane::Converse | Lane::ConverseOther => Some(
            refused
                .insert_header("x-amzn-errortype", "ValidationException")
                .set_body_json(json!({"message": FORCED_TOOL_CHOICE_REJECTION})),
        ),
        Lane::Chat => Some(refused.set_body_json(json!({
            "error": {"type": "invalid_request_error", "code": "unsupported_parameter",
                      "param": FORCED, "message": "unsupported"}}))),
        Lane::Gemini | Lane::Responses | Lane::ResponsesMantle => None,
    }
}

fn crc32(bytes: &[u8]) -> u32 {
    !bytes.iter().fold(u32::MAX, |crc, byte| {
        (0..8).fold(crc ^ u32::from(*byte), |crc, _| {
            (crc >> 1) ^ (0xEDB8_8320 * (crc & 1))
        })
    })
}

/// One AWS event-stream frame; the egress's decoder checks both checksums.
fn aws_frame(event: &str, payload: &Value) -> Vec<u8> {
    let mut headers = Vec::new();
    for (name, value) in [(":message-type", "event"), (":event-type", event)] {
        headers.push(u8::try_from(name.len()).expect("short name"));
        headers.extend(name.as_bytes());
        headers.push(7);
        headers.extend(
            u16::try_from(value.len())
                .expect("short value")
                .to_be_bytes(),
        );
        headers.extend(value.as_bytes());
    }
    let payload = payload.to_string();
    let length = |n: usize| u32::try_from(n).expect("short frame").to_be_bytes();
    let mut frame = Vec::new();
    frame.extend(length(16 + headers.len() + payload.len()));
    frame.extend(length(headers.len()));
    frame.extend(crc32(&frame).to_be_bytes());
    frame.extend(headers);
    frame.extend(payload.as_bytes());
    frame.extend(crc32(&frame).to_be_bytes());
    frame
}

fn anthropic_events() -> [Value; 6] {
    [
        json!({"type": "message_start", "message": {
            "id": "msg_1", "type": "message", "role": "assistant", "model": WIRE, "content": [],
            "stop_reason": null, "usage": {"input_tokens": 3, "output_tokens": 0}}}),
        json!({"type": "content_block_start", "index": 0,
               "content_block": {"type": "text", "text": ""}}),
        json!({"type": "content_block_delta", "index": 0,
               "delta": {"type": "text_delta", "text": "ok"}}),
        json!({"type": "content_block_stop", "index": 0}),
        json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"},
               "usage": {"output_tokens": 1}}),
        json!({"type": "message_stop"}),
    ]
}

fn sse(events: &[Value]) -> ResponseTemplate {
    let wire: String = events
        .iter()
        .map(|event| match event["type"].as_str() {
            Some(name) => format!("event: {name}\ndata: {event}\n\n"),
            None => format!("data: {event}\n\n"),
        })
        .collect();
    ResponseTemplate::new(200).set_body_raw(wire, "text/event-stream")
}

/// The lane's success, streamed.
pub(super) fn streamed(lane: Lane) -> ResponseTemplate {
    let ok = ResponseTemplate::new(200);
    match lane {
        Lane::Anthropic => sse(&anthropic_events()),
        Lane::Invoke => {
            let frames = anthropic_events().map(|event| {
                let bytes = base64::prelude::BASE64_STANDARD.encode(event.to_string());
                aws_frame("chunk", &json!({"bytes": bytes}))
            });
            ok.set_body_raw(frames.concat(), EVENT_STREAM)
        }
        Lane::Converse | Lane::ConverseOther => {
            let usage = json!({"inputTokens": 3, "outputTokens": 1, "totalTokens": 4});
            let frames = [
                ("messageStart", json!({"role": "assistant"})),
                (
                    "contentBlockDelta",
                    json!({"contentBlockIndex": 0, "delta": {"text": "ok"}}),
                ),
                ("contentBlockStop", json!({"contentBlockIndex": 0})),
                ("messageStop", json!({"stopReason": "end_turn"})),
                (
                    "metadata",
                    json!({"usage": usage, "metrics": {"latencyMs": 1}}),
                ),
            ]
            .map(|(event, payload)| aws_frame(event, &payload));
            ok.set_body_raw(frames.concat(), EVENT_STREAM)
        }
        Lane::Chat => {
            let chunk = |delta: Value, finish: Value| {
                json!({"id": "c1", "object": "chat.completion.chunk", "created": 1, "model": WIRE,
                       "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]})
            };
            sse(&[
                chunk(json!({"role": "assistant", "content": "ok"}), Value::Null),
                chunk(json!({}), json!("stop")),
            ])
        }
        Lane::Gemini => sse(&[lane.success()]),
        Lane::Responses | Lane::ResponsesMantle => sse(&[
            json!({"type": "response.output_item.added", "output_index": 0,
                   "item": {"type": "message", "id": "m1", "role": "assistant",
                            "status": "in_progress", "content": []}}),
            json!({"type": "response.output_text.delta", "output_index": 0, "content_index": 0,
                   "item_id": "m1", "delta": "ok"}),
            json!({"type": "response.completed", "response": lane.success()}),
        ]),
    }
}

/// Dispatch `row` whole or streamed to a target whose refusal has lapsed, over
/// a claimed re-check. Returns whether it was served and what it settled.
async fn dispatch(
    row: &Row,
    stream: bool,
    answer: ResponseTemplate,
) -> (Chain, bool, DispatchMeta) {
    let name = row.name();
    let lapsed = [(row.lane, Restriction::Lapsed)];
    let chain = Chain::restricting(FORCED, &lapsed, vec![answer]).await;
    let surface = DispatchSurface::Complete;
    let (_, claims) = chain
        .router
        .dispatch_chain_for_request(&row.request(), surface)
        .expect("served");
    assert_eq!(claims.len(), 1, "{name}: premise: the turn claims it");
    drop(crate::router::LearnedProbeGuard::armed(
        chain.router.learned_capabilities.clone(),
        claims,
        "complete",
    ));

    let (served, meta) = if stream {
        let out = chain
            .router
            .stream_with_options(row.request(), RouterOptions::default())
            .await;
        let served = match out.result {
            Ok(chunks) => chunks.all(|chunk| async move { chunk.is_ok() }).await,
            Err(_) => false,
        };
        (served, out.meta)
    } else {
        let out = chain.complete(row.request()).await;
        (out.result.is_ok(), out.meta)
    };

    let received = chain.servers[0].received_requests().await;
    let received = received.expect("recording");
    assert_eq!(received.len(), 1, "{name}");
    let body: Value = serde_json::from_slice(&received[0].body).expect("a JSON body");
    let wire = [
        "/tool_choice",
        "/toolConfig/toolChoice",
        "/toolConfig/functionCallingConfig",
    ]
    .iter()
    .find_map(|slot| body.pointer(slot));
    assert_eq!(wire.unwrap_or(&Value::Null), &row.wire, "{name}: premise");
    (chain, served, meta)
}

/// Every row whole and streamed, with whether its body forces a call.
fn every_dispatch() -> Vec<(Row, bool, bool)> {
    let sides = [(left_out as fn() -> Vec<Row>, false), (carried, true)];
    let mut out = Vec::new();
    for (rows, forces) in sides {
        for stream in [false, true] {
            out.extend(rows().into_iter().map(|row| (row, forces, stream)));
        }
    }
    out
}

#[tokio::test]
async fn a_success_clears_a_refused_forced_choice_only_where_the_body_forces_a_call() {
    let mut wrong = Vec::new();
    for (row, forces, stream) in every_dispatch() {
        let answer = if stream {
            streamed(row.lane)
        } else {
            row.lane.answer()
        };

        let (chain, served, meta) = dispatch(&row, stream, answer).await;

        let name = format!("{} stream={stream}", row.name());
        assert!(served, "{name}");
        let cleared = meta.cleared_capabilities.len();
        let kept = chain.entry(FORCED).is_some_and(|entry| {
            matches!(entry.verdict, EntryVerdict::Negative) && !entry.in_flight
        });
        if (cleared, kept) != (usize::from(forces), !forces) {
            wrong.push(format!("{name}: cleared={cleared} kept={kept}"));
        }
    }
    assert!(wrong.is_empty(), "{} rows: {wrong:#?}", wrong.len());
}

#[tokio::test]
async fn a_rejection_renews_a_refused_forced_choice_only_where_the_body_forces_a_call() {
    let mut wrong = Vec::new();
    for (row, forces, stream) in every_dispatch() {
        let Some(answer) = refusal(row.lane) else {
            continue;
        };

        let (chain, served, meta) = dispatch(&row, stream, answer).await;

        let name = format!("{} stream={stream}", row.name());
        assert!(!served, "{name}");
        let learned: Vec<_> = meta
            .learned_capabilities
            .iter()
            .map(|event| (event.capability_key.as_str(), event.evidence_class))
            .collect();
        let refused = [(FORCED, Some(RECHECK_REFUSED))];
        let entry = chain.entry(FORCED).expect("the refusal stays");
        assert!(!entry.in_flight, "{name}: a later turn can check again");
        let failures = entry.consecutive_failed_probes;
        if learned != refused[..usize::from(forces)] || failures != u32::from(forces) {
            wrong.push(format!("{name}: learned={learned:?} failures={failures}"));
        }
    }
    assert!(wrong.is_empty(), "{} rows: {wrong:#?}", wrong.len());
}
