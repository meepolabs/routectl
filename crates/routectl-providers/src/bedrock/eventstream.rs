//! Bedrock streaming response decoder.
//!
//! Bedrock streams responses in `application/vnd.amazon.eventstream`
//! framing -- a binary format with per-frame headers (`:event-type`,
//! `:content-type`, etc.) and a JSON payload. This module turns the
//! byte stream from `reqwest` into a `Stream<Item = Result<ChatChunk>>`.
//!
//! ## InvokeModel-stream frame shapes
//!
//! - `chunk` frames carry the actual model output. Their JSON payload
//!   is `{"bytes": "<base64>"}` where the base64-decoded bytes are an
//!   inner JSON object representing one Anthropic Messages API SSE
//!   event (`message_start`, `content_block_delta`, `message_stop`,
//!   etc.). We delegate that inner parsing to `anthropic_api::sse::SseState`.
//! - exception frames (`internalServerException`, `modelStreamErrorException`,
//!   `validationException`, `throttlingException`,
//!   `serviceUnavailableException`) carry an error JSON we map to
//!   `Error::Upstream`.
//!
//! ## Converse-stream frame shapes
//!
//! AWS-shaped event types (`messageStart`, `contentBlockStart`,
//! `contentBlockDelta`, `contentBlockStop`, `messageStop`, `metadata`).
//! Translation to ChatChunk lives in `converse::eventstream`; this
//! module handles only the framing layer shared by both shapes.

use aws_smithy_types::event_stream::Message;
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64_STANDARD;
use bytes::Bytes;
use futures::stream::{BoxStream, Stream};
use serde_json::Value;

use routectl_core::wire_check::{SseFrame, WireTap};
use routectl_core::{
    ChatChunk, Error, OpeningUsageOrigin, ReplyDefect, ReplyReadFailure, RequestObservation, Result,
};

use super::BedrockApiShape;
use super::frame::{self, FrameHandler, FrameLabel};
use super::invoke::PROVIDER_KIND;
use crate::anthropic_api::sse::{self, SseState};
use crate::anthropic_api::types::SseEvent;
use crate::stream_completion::StreamCompletion;

/// Per-frame handler for the Anthropic-shape Invoke stream. Holds the
/// `SseState` that accumulates across `chunk` frames and the record of
/// whether the inner `message_stop` arrived; the framing layer owns
/// everything up to the decoded `Message`.
struct InvokeFrameHandler {
    sse_state: SseState,
    completion: StreamCompletion<SseEvent>,
    had_output: bool,
    /// Whether the last frame was skipped because its payload did not parse,
    /// so an end without `message_stop` may be the loss of that very event.
    last_frame_unparsed: bool,
    response_tap: Option<WireTap>,
}

impl FrameHandler for InvokeFrameHandler {
    fn on_frame(&mut self, provider_id: &str, message: Message) -> Result<Vec<ChatChunk>> {
        if let Some(tap) = self.response_tap.as_ref() {
            fold_invoke_frame(tap, &message);
        }
        self.last_frame_unparsed = false;
        let chunk = handle_invoke_frame(
            provider_id,
            message,
            &mut self.sse_state,
            &mut self.completion,
            &mut self.last_frame_unparsed,
        )?;
        self.had_output |= chunk.is_some();
        Ok(chunk.into_iter().collect())
    }

    fn on_eof(&mut self, provider_id: &str) -> Result<Vec<ChatChunk>> {
        if let Err(e) = self.completion.end_of_stream(provider_id) {
            tracing::warn!(
                provider = %provider_id,
                lane = PROVIDER_KIND,
                had_output = self.had_output,
                "bedrock invoke stream: upstream closed before message_stop"
            );
            if self.last_frame_unparsed {
                self.on_read_failure(ReplyReadFailure::Unreadable);
                return Err(crate::stream_completion::unread_terminal(
                    PROVIDER_KIND,
                    provider_id,
                    ReplyDefect::whole("unreadable last frame"),
                ));
            }
            return Err(e);
        }
        Ok(Vec::new())
    }

    fn on_read_failure(&mut self, failure: ReplyReadFailure) {
        self.completion.note_read_failure(failure);
    }
}

/// Fold the Anthropic Messages event a `chunk` frame carries into `tap`'s
/// response assembler. Any other frame folds nothing; an exception frame
/// ends the stream through the provider's own error, which the caller
/// reports as the stream's exit.
fn fold_invoke_frame(tap: &WireTap, message: &Message) {
    if !matches!(frame::frame_type(message), frame::FrameType::Event("chunk")) {
        return;
    }
    let Some(decoded) = serde_json::from_slice::<Value>(message.payload())
        .ok()
        .and_then(|outer| {
            outer
                .get("bytes")
                .and_then(Value::as_str)
                .and_then(|b64| B64_STANDARD.decode(b64).ok())
        })
    else {
        return;
    };
    tap.push_response_frame(SseFrame::new(None, &String::from_utf8_lossy(&decoded)));
}

/// Decode Bedrock InvokeModel-stream frames into routectl `ChatChunk`s.
///
/// `byte_stream` is the body of a `/invoke-with-response-stream` HTTP
/// response from `reqwest`. The shared `frame::decode_frames` driver
/// handles the AWS-eventstream framing; this function supplies only the
/// Anthropic-SSE payload interpretation.
///
/// Usage is attributed to the vendor endpoint; a caller that knows the
/// response came from elsewhere uses the provider's own decode path.
pub fn invoke_stream<S>(
    provider_id: String,
    byte_stream: S,
) -> BoxStream<'static, Result<ChatChunk>>
where
    S: Stream<Item = std::result::Result<Bytes, reqwest::Error>> + Send + 'static,
{
    invoke_stream_from(provider_id, byte_stream, true, false, None, None)
}

fn invoke_stream_from<S>(
    provider_id: String,
    byte_stream: S,
    from_vendor_endpoint: bool,
    captures_unknowns: bool,
    response_tap: Option<WireTap>,
    observation: Option<RequestObservation>,
) -> BoxStream<'static, Result<ChatChunk>>
where
    S: Stream<Item = std::result::Result<Bytes, reqwest::Error>> + Send + 'static,
{
    let sse_state = SseState::default().with_opening_origin(OpeningUsageOrigin::BedrockInvoke);
    let sse_state = if from_vendor_endpoint {
        sse_state.with_vendor_opening()
    } else {
        sse_state
    };
    let sse_state = if captures_unknowns {
        sse_state.with_unmodeled_carriage()
    } else {
        sse_state
    };
    let handler = InvokeFrameHandler {
        sse_state,
        completion: StreamCompletion::new(PROVIDER_KIND, sse::is_terminal_event)
            .with_observation(observation),
        had_output: false,
        last_frame_unparsed: false,
        response_tap,
    };
    frame::decode_frames(provider_id, byte_stream, handler, FrameLabel::Invoke)
}

/// Decode a Bedrock streaming response body for `shape`, attributing its
/// usage to the vendor only when `endpoint` -- the URL that actually
/// answered -- is the Bedrock-runtime endpoint for `region`. A stream that
/// ends before its terminal event is counted on `observation`. An Invoke
/// stream keeps the members the canonical chunk has no slot for when
/// `captures_unknowns`; a Converse stream never does.
#[expect(clippy::too_many_arguments)]
pub(crate) fn response_stream<S>(
    shape: BedrockApiShape,
    provider_id: String,
    region: &str,
    endpoint: &reqwest::Url,
    byte_stream: S,
    captures_unknowns: bool,
    response_tap: Option<WireTap>,
    observation: Option<RequestObservation>,
) -> BoxStream<'static, Result<ChatChunk>>
where
    S: Stream<Item = std::result::Result<Bytes, reqwest::Error>> + Send + 'static,
{
    let from_vendor = super::endpoint::is_bedrock_runtime_endpoint(region, endpoint);
    match shape {
        BedrockApiShape::Invoke => invoke_stream_from(
            provider_id,
            byte_stream,
            from_vendor,
            captures_unknowns,
            response_tap,
            observation,
        ),
        BedrockApiShape::Converse => super::converse::eventstream_stream_from(
            provider_id,
            byte_stream,
            from_vendor,
            observation,
        ),
    }
}

/// Decode Bedrock ConverseStream frames into routectl `ChatChunk`s.
/// Delegates to `super::converse::eventstream_stream` for the
/// Converse-specific frame routing; this wrapper exists so the
/// dispatch site in `super::mod` can call a stable name regardless of
/// which sub-module owns the impl.
pub fn converse_stream<S>(
    provider_id: String,
    byte_stream: S,
) -> BoxStream<'static, Result<ChatChunk>>
where
    S: Stream<Item = std::result::Result<Bytes, reqwest::Error>> + Send + 'static,
{
    super::converse::eventstream_stream(provider_id, byte_stream)
}

/// Map a single decoded eventstream frame into an optional ChatChunk.
/// Returns `Ok(None)` for non-content frames (no-op) and `Err` for
/// upstream exception frames. Every decoded inner Anthropic event is
/// shown to `completion` before it is applied. `skipped` is set when the
/// payload did not parse and the frame was passed over.
fn handle_invoke_frame(
    provider_id: &str,
    message: Message,
    sse_state: &mut SseState,
    completion: &mut StreamCompletion<SseEvent>,
    skipped: &mut bool,
) -> Result<Option<ChatChunk>> {
    let payload_bytes = message.payload();
    let event_type = match frame::frame_type(&message) {
        frame::FrameType::Event(name) => name.to_string(),
        // A protocol-typed failure frame. Every exception ends the stream,
        // recognized member name or not -- skipping one truncates the
        // response while the breaker records the seat healthy.
        frame::FrameType::Exception(name) => {
            return Err(frame::exception_error(provider_id, name, payload_bytes));
        }
        frame::FrameType::Untyped => {
            tracing::debug!(
                provider = provider_id,
                "bedrock: skipping eventstream frame with no :message-type or :event-type"
            );
            return Ok(None);
        }
    };

    match event_type.as_str() {
        "chunk" => {
            // Payload is JSON: { "bytes": "<base64>" } where the
            // base64-decoded bytes is an Anthropic Messages SSE event.
            //
            // A malformed chunk's outer JSON would be stream-fatal.
            // Demote to `Ok(None)` + WARN so a single bad frame
            // doesn't kill an in-flight response. The failed frame's
            // bytes never reach the SSE state machine, and `sse_state`
            // is tolerant to one missing event.
            let outer: Value = match serde_json::from_slice(payload_bytes) {
                Ok(v) => v,
                Err(e) => {
                    tracing::warn!(
                        provider = %provider_id,
                        err = %e,
                        raw_len = payload_bytes.len(),
                        "bedrock chunk payload not JSON; skipping"
                    );
                    *skipped = true;
                    return Ok(None);
                }
            };
            let b64 = if let Some(s) = outer.get("bytes").and_then(|v| v.as_str()) {
                s
            } else {
                // Missing `bytes` field -- treat symmetrically with
                // the malformed-outer-JSON arm above: WARN and skip
                // the frame rather than killing the stream. One
                // malformed frame should not abort an in-flight
                // response.
                tracing::warn!(
                    provider = %provider_id,
                    "bedrock chunk payload missing `bytes` field; skipping"
                );
                *skipped = true;
                return Ok(None);
            };
            let decoded = B64_STANDARD.decode(b64).map_err(|e| {
                completion.note_read_failure(ReplyReadFailure::Unreadable);
                Error::stream_rejected(
                    format!("bedrock chunk bytes not valid base64: {e}"),
                    ReplyDefect::at("bytes", "not valid base64"),
                )
            })?;
            // Use `from_utf8_lossy` rather than strict `from_utf8`.
            // A multi-byte char (emoji, CJK character) split exactly
            // across two SSE chunk boundaries would surface as
            // `Streaming("not valid utf-8")` and kill the stream.
            // Replacement with U+FFFD lets the response finish; the
            // model rarely emits a single replacement char where
            // text was intended.
            let inner_owned = String::from_utf8_lossy(&decoded).into_owned();
            let inner = inner_owned.as_str();
            // Detect Anthropic-shape `error` events injected into an
            // otherwise-200 stream (e.g. `overloaded_error` mid-stream).
            // The default SseState swallows these as `Ok(None)` -- we
            // need to surface them to the client so the stream doesn't
            // end silently in the middle of a generation.
            if let Ok(parsed) = serde_json::from_str::<Value>(inner)
                && parsed.get("type").and_then(|v| v.as_str()) == Some("error")
            {
                let err_type = parsed
                    .pointer("/error/type")
                    .and_then(|v| v.as_str())
                    .unwrap_or("error");
                let err_msg = parsed
                    .pointer("/error/message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("upstream signaled error event mid-stream");
                let status = crate::anthropic_error::anthropic_error_type_to_status(err_type);
                if matches!(err_type, "authentication_error" | "permission_error") {
                    tracing::warn!(
                        provider = %provider_id,
                        event_type = err_type,
                        message = %routectl_core::upstream_text_for_log(err_msg),
                        "bedrock in-stream auth/permission exception",
                    );
                }
                return Err(Error::upstream(
                    provider_id,
                    status,
                    format!("{err_type}: {err_msg}"),
                ));
            }
            let decoded = sse::decode_event(inner).inspect_err(|_| {
                completion.note_read_failure(ReplyReadFailure::Unreadable);
            });
            decoded.and_then(|ev| {
                completion.observe(&ev);
                sse_state.apply_event(provider_id, ev)
            })
        }
        // An upstream that violates the protocol by naming an exception in
        // `:event-type` (with `:message-type: event`, or absent) still
        // classifies as a failure rather than an unknown frame to skip.
        name if crate::aws_error::aws_stream_exception_status(name).is_some() => {
            Err(frame::exception_error(provider_id, name, payload_bytes))
        }
        // Unknown frame types -- log and skip rather than fail. AWS
        // adds new events occasionally and we don't want clients
        // breaking on extensions.
        other => {
            tracing::debug!(
                provider = provider_id,
                event_type = %routectl_core::upstream_text_for_log(other),
                "bedrock: skipping unknown eventstream frame"
            );
            Ok(None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aws_smithy_types::event_stream::{Header, HeaderValue, Message};
    use base64::Engine;
    use bytes::Bytes;
    use futures::stream::StreamExt;
    use routectl_core::Error;

    fn make_frame(event_type: &str, payload_json: &str) -> Message {
        Message::new(Bytes::from(payload_json.to_string().into_bytes()))
            .add_header(Header::new(
                ":message-type",
                HeaderValue::String("event".to_string().into()),
            ))
            .add_header(Header::new(
                ":event-type",
                HeaderValue::String(event_type.to_string().into()),
            ))
    }

    /// A frame in the shape AWS actually uses for a modeled exception:
    /// `:message-type: "exception"` with the member name in
    /// `:exception-type` and NO `:event-type` header.
    fn make_exception_frame(exception_type: &str, payload_json: &str) -> Message {
        Message::new(Bytes::from(payload_json.to_string().into_bytes()))
            .add_header(Header::new(
                ":message-type",
                HeaderValue::String("exception".to_string().into()),
            ))
            .add_header(Header::new(
                ":exception-type",
                HeaderValue::String(exception_type.to_string().into()),
            ))
    }

    /// Wire bytes of one `chunk` frame wrapping the Anthropic `inner` event.
    fn chunk_bytes(inner: &str) -> Vec<u8> {
        let b64 = B64_STANDARD.encode(inner.as_bytes());
        let payload = format!(r#"{{"bytes":"{b64}"}}"#);
        let mut buf = Vec::new();
        aws_smithy_eventstream::frame::write_message_to(&make_frame("chunk", &payload), &mut buf)
            .expect("encode eventstream frame");
        buf
    }

    /// The closing `message_stop` chunk frame of a complete Invoke stream.
    fn message_stop_bytes() -> Vec<u8> {
        chunk_bytes(r#"{"type":"message_stop"}"#)
    }

    fn invoke_completion() -> StreamCompletion<SseEvent> {
        StreamCompletion::new(PROVIDER_KIND, sse::is_terminal_event)
    }

    fn handle(event_type: &str, payload: &str) -> Result<Option<ChatChunk>> {
        let mut sse_state = SseState::default();
        handle_invoke_frame(
            "test-bedrock",
            make_frame(event_type, payload),
            &mut sse_state,
            &mut invoke_completion(),
            &mut false,
        )
    }

    #[test]
    fn throttling_exception_maps_to_429() {
        let payload = r#"{"message":"slow down"}"#;
        let err = handle("throttlingException", payload).unwrap_err();
        match err {
            Error::Upstream { status, body, .. } => {
                assert_eq!(status, 429);
                assert!(body.contains("slow down"), "body: {body}");
            }
            other => panic!("expected Upstream, got {other:?}"),
        }
    }

    #[test]
    fn validation_exception_maps_to_400() {
        let payload = r#"{"Message":"bad model id"}"#;
        let err = handle("validationException", payload).unwrap_err();
        match err {
            Error::Upstream { status, body, .. } => {
                assert_eq!(status, 400);
                assert!(body.contains("bad model id"));
            }
            other => panic!("expected Upstream, got {other:?}"),
        }
    }

    #[test]
    fn service_unavailable_maps_to_503() {
        let err = handle("serviceUnavailableException", "{}").unwrap_err();
        match err {
            Error::Upstream { status, .. } => assert_eq!(status, 503),
            other => panic!("expected Upstream, got {other:?}"),
        }
    }

    #[test]
    fn internal_server_exception_maps_to_500() {
        let err = handle("internalServerException", "{}").unwrap_err();
        match err {
            Error::Upstream { status, .. } => assert_eq!(status, 500),
            other => panic!("expected Upstream, got {other:?}"),
        }
    }

    /// Every exception member an upstream names in `:event-type` (the
    /// protocol-violating framing) fails the stream with its documented
    /// status. One row per member, so a name dropped from the fallback arm
    /// reads as a skipped frame and fails its row.
    #[test]
    fn event_type_exception_members_map_to_documented_status() {
        let cases = [
            ("throttlingException", 429),
            ("validationException", 400),
            ("serviceUnavailableException", 503),
            ("accessDeniedException", 403),
            ("unauthorizedException", 401),
            ("modelStreamErrorException", 424),
            ("modelTimeoutException", 408),
            ("internalServerException", 500),
        ];
        for (name, want) in cases {
            let res = handle(name, r#"{"message":"m"}"#);

            match res {
                Err(Error::Upstream { status, .. }) => assert_eq!(status, want, "{name}"),
                other => panic!("{name}: expected Upstream error, got {other:?}"),
            }
        }
    }

    #[test]
    fn event_type_model_timeout_exception_maps_to_408() {
        let err = handle("modelTimeoutException", r#"{"message":"too slow"}"#).unwrap_err();

        match err {
            Error::Upstream { status, body, .. } => {
                assert_eq!(status, 408);
                assert!(body.contains("too slow"), "body: {body}");
            }
            other => panic!("expected Upstream, got {other:?}"),
        }
    }

    #[test]
    fn unknown_event_type_is_skipped_not_error() {
        let res = handle("someBrandNewEventType", "{}");
        assert!(matches!(res, Ok(None)), "got {res:?}");
    }

    /// The wire shape AWS actually sends when it throttles mid-stream:
    /// `:message-type: exception` + `:exception-type: throttlingException`,
    /// no `:event-type`. Classifying on `:event-type` alone made this frame
    /// unrecognized, so the response truncated silently and the breaker
    /// recorded the throttled seat healthy.
    #[test]
    fn protocol_shaped_throttling_exception_frame_maps_to_429() {
        let mut sse_state = SseState::default();
        let err = handle_invoke_frame(
            "test-bedrock",
            make_exception_frame("throttlingException", r#"{"message":"slow down"}"#),
            &mut sse_state,
            &mut invoke_completion(),
            &mut false,
        )
        .unwrap_err();
        match err {
            Error::Upstream { status, body, .. } => {
                assert_eq!(status, 429);
                assert!(body.contains("slow down"), "body: {body}");
            }
            other => panic!("expected Upstream, got {other:?}"),
        }
    }

    /// A protocol-typed exception whose member name we do not know must
    /// still end the stream -- failing closed as a 500 rather than being
    /// skipped as an unknown frame.
    #[test]
    fn unknown_exception_type_fails_closed_as_500() {
        let mut sse_state = SseState::default();
        let err = handle_invoke_frame(
            "test-bedrock",
            make_exception_frame("someFutureAwsException", r#"{"message":"nope"}"#),
            &mut sse_state,
            &mut invoke_completion(),
            &mut false,
        )
        .unwrap_err();
        match err {
            Error::Upstream { status, .. } => assert_eq!(status, 500),
            other => panic!("expected Upstream, got {other:?}"),
        }
    }

    /// A frame naming neither `:message-type` nor `:event-type` carries
    /// nothing decodable and nothing marking it a failure -- skip it.
    #[test]
    fn frame_with_no_type_headers_is_skipped() {
        let mut sse_state = SseState::default();
        let bare = Message::new(Bytes::from_static(b"{}"));
        let res = handle_invoke_frame(
            "test-bedrock",
            bare,
            &mut sse_state,
            &mut invoke_completion(),
            &mut false,
        );
        assert!(matches!(res, Ok(None)), "got {res:?}");
    }

    #[test]
    fn chunk_payload_missing_bytes_field_skips_frame() {
        // After the symmetric-skip fix, a chunk frame missing the
        // `bytes` field should produce Ok(None) and a WARN -- not a
        // stream-fatal Err. This mirrors the behavior for malformed
        // outer JSON.
        let payload = r#"{"not_bytes":"oops"}"#;
        let res = handle("chunk", payload);
        match res {
            Ok(None) => {} // expected: frame skipped
            Ok(Some(_)) => panic!("missing-bytes chunk should skip, not yield a chunk"),
            Err(e) => {
                panic!("regression: missing-bytes chunk returned Err instead of Ok(None): {e:?}")
            }
        }
    }

    #[test]
    fn chunk_with_invalid_base64_errors() {
        let payload = r#"{"bytes":"!!!not-base64!!!"}"#;
        let err = handle("chunk", payload).unwrap_err();
        match err {
            Error::Streaming(msg) => assert!(msg.contains("not valid base64"), "got: {msg}"),
            other => panic!("expected Streaming, got {other:?}"),
        }
    }

    #[test]
    fn anthropic_overloaded_error_in_stream_surfaces_as_529() {
        let inner = r#"{"type":"error","error":{"type":"overloaded_error","message":"slow"}}"#;
        let b64 = base64::engine::general_purpose::STANDARD.encode(inner.as_bytes());
        let payload = format!(r#"{{"bytes":"{b64}"}}"#);
        let err = handle("chunk", &payload).unwrap_err();
        match err {
            Error::Upstream { status, body, .. } => {
                assert_eq!(status, 529, "expected 529 for overloaded_error");
                assert!(body.contains("overloaded_error"), "body: {body}");
                assert!(body.contains("slow"), "body: {body}");
            }
            other => panic!("expected Upstream, got {other:?}"),
        }
    }

    /// The in-stream Anthropic auth error WARN scrubs a principal from the
    /// error message and keeps the clean text beside it.
    #[test]
    fn in_stream_auth_error_warn_redacts_a_principal_and_keeps_clean_text() {
        for err_type in ["authentication_error", "permission_error"] {
            let inner = format!(
                r#"{{"type":"error","error":{{"type":"{err_type}","message":"User: arn:aws:iam::123456789012:role/ops-role denied. SENTINEL-CLEAN-TEXT"}}}}"#
            );
            let b64 = base64::engine::general_purpose::STANDARD.encode(inner.as_bytes());
            let payload = format!(r#"{{"bytes":"{b64}"}}"#);
            let events = routectl_testkit::capture_events(|| {
                let _ = handle("chunk", &payload);
            });

            // The explicit `message` field takes the event's message slot, so
            // the whole rendered event is checked.
            let warns: Vec<_> = events
                .iter()
                .filter(|e| e.level == tracing::Level::WARN)
                .collect();
            assert_eq!(warns.len(), 1, "{err_type}: {events:?}");
            let message = std::iter::once(warns[0].message.as_str())
                .chain(warns[0].fields.iter().map(|(_, v)| v.as_str()))
                .collect::<Vec<_>>()
                .join(" ");
            assert!(!message.contains("arn:aws"), "{err_type}: {message}");
            assert!(!message.contains("123456789012"), "{err_type}: {message}");
            assert!(message.contains("[redacted]"), "{err_type}: {message}");
            assert!(
                message.contains("SENTINEL-CLEAN-TEXT"),
                "{err_type}: {message}"
            );
        }
    }

    /// The DEBUG line for a skipped unknown frame renders the upstream-
    /// authored `:event-type` scrubbed: a credential- or principal-shaped
    /// name is redacted while a clean name (and clean text beside a
    /// redaction) survives verbatim.
    #[test]
    fn unknown_event_type_debug_line_is_scrubbed_and_clean_names_survive() {
        const ARN: &str = "arn:aws:iam::123456789012:role/ops-role";
        const KEY: &str = "sk-proj-PlantedFrameNameKey0123456789";
        let rows: [(&str, String, &str, Option<&str>); 4] = [
            ("arn", ARN.to_string(), "[redacted]", Some(ARN)),
            ("vendor_key", KEY.to_string(), "[redacted]", Some(KEY)),
            (
                "clean_beside_key",
                format!("sentinelFrame {KEY}"),
                "sentinelFrame [redacted]",
                Some(KEY),
            ),
            (
                "clean_sentinel",
                "sentinelFutureFrame".to_string(),
                "sentinelFutureFrame",
                None,
            ),
        ];
        for (name, event_type, expected, planted) in rows {
            let events = routectl_testkit::capture_events(|| {
                let res = handle(&event_type, "{}");
                assert!(matches!(res, Ok(None)), "{name}: {res:?}");
            });

            let rendered: Vec<_> = events
                .iter()
                .filter(|e| e.message.contains("skipping unknown eventstream frame"))
                .map(|e| e.field("event_type"))
                .collect();
            assert_eq!(rendered, [Some(expected)], "{name}: {events:?}");
            if let Some(planted) = planted {
                let leaked = events.iter().any(|e| {
                    e.message.contains(planted) || e.fields.iter().any(|(_, v)| v.contains(planted))
                });
                assert!(
                    !leaked,
                    "{name}: planted value reached a log line: {events:?}"
                );
            }
        }
    }

    /// The bare `Error` message an Anthropic OAuth 429 carries is no scope
    /// row inside a stream: the row is evidence only on a non-success
    /// response.
    #[test]
    fn anthropic_rate_limit_error_in_stream_surfaces_as_429_without_scope_row() {
        let inner = r#"{"type":"error","error":{"type":"rate_limit_error","message":"Error"}}"#;
        let b64 = base64::engine::general_purpose::STANDARD.encode(inner.as_bytes());
        let payload = format!(r#"{{"bytes":"{b64}"}}"#);
        let err = handle("chunk", &payload).unwrap_err();
        assert_eq!(err.scope_row(), None);
        match err {
            Error::Upstream { status, .. } => assert_eq!(status, 429),
            other => panic!("expected Upstream, got {other:?}"),
        }
    }

    // The MAX_FRAME_BYTES cap (8 MB) is documented at the const
    // declaration. We don't add a constant-on-constant assertion
    // here because clippy folds it; if the constant ever drifts
    // below 1 MB or above 64 MB, code review (or this comment) is
    // the place to catch that.

    /// Regression: a Bedrock eventstream frame split exactly at
    /// the 12-byte prelude boundary across two HTTP body chunks must
    /// still decode cleanly. Without the drain this surfaces as an
    /// `InvalidUtf8String` error inside smithy because the cursor
    /// position wasn't drained from our buffer when the decoder
    /// returned `Incomplete` -- the second iteration's fresh cursor
    /// re-read the prelude bytes as the headers section.
    ///
    /// A neighboring bug fell out of the same fix: the
    /// advertised-length DoS guard reads `buffer[0..4]` as the next
    /// frame's `total_length`, but only when no prelude has been
    /// previously consumed. The fix tracks this via the
    /// `smithy_has_prelude_buffered` flag so the cap check skips
    /// post-Incomplete iterations -- otherwise the first 4 bytes of
    /// the headers section get misread as a frame size of ~188 MB
    /// and the cap fires spuriously.
    #[tokio::test]
    async fn frame_split_at_prelude_boundary_streaming() {
        // Construct a `chunk` event whose payload is a base64-wrapped
        // Anthropic SSE event. Use `ping` because it's the simplest
        // shape that SseState accepts without further deltas.
        let inner = r#"{"type":"ping"}"#;
        let b64 = B64_STANDARD.encode(inner.as_bytes());
        let payload = format!(r#"{{"bytes":"{b64}"}}"#);
        let frame = make_frame("chunk", &payload);

        // Encode the frame to its on-the-wire bytes.
        let mut buf = Vec::new();
        aws_smithy_eventstream::frame::write_message_to(&frame, &mut buf)
            .expect("encode eventstream frame");
        assert!(buf.len() > 12, "frame must be larger than its 12B prelude");

        // Split at exactly byte 12 -- the prelude boundary. This is
        // the worst case because smithy reads the prelude into its
        // internal state on the first decode call and returns
        // Incomplete; without our drain, the next call reads the
        // prelude bytes again as headers.
        let (head, tail) = buf.split_at(12);
        let head = Bytes::copy_from_slice(head);
        let mut tail = tail.to_vec();
        tail.extend_from_slice(&message_stop_bytes());
        let tail = Bytes::from(tail);

        let byte_stream = futures::stream::iter(vec![Ok(head), Ok(tail)]);
        let mut chunks = invoke_stream("test-bedrock".to_string(), byte_stream);

        // The `ping` event maps to no ChatChunk (sse_state returns
        // None) but it MUST NOT fail the stream. Without the drain
        // this would yield an Err via the InvalidUtf8String path;
        // with the drain but without the cap-check skip, it would
        // fire the `advertised ... exceeds cap` error.
        while let Some(item) = chunks.next().await {
            match item {
                Ok(_) => {}
                Err(e) => panic!("regression: stream errored on prelude-split frame: {e:?}"),
            }
        }
    }

    /// Second-order test: when an upstream sends just a 12-byte
    /// prelude and then closes the connection, we drain the prelude
    /// (so `buffer.is_empty()` is true) but smithy still has a
    /// partial frame staged. Without the second-fix the EOF check
    /// returned `Ok(())` to the caller, hiding the truncation. Now
    /// the `smithy_has_prelude_buffered` half of the EOF check fires.
    #[tokio::test]
    async fn eof_after_prelude_only_yields_truncation_error() {
        // Build a real frame, then take only its 12-byte prelude.
        let inner = r#"{"type":"ping"}"#;
        let b64 = B64_STANDARD.encode(inner.as_bytes());
        let payload = format!(r#"{{"bytes":"{b64}"}}"#);
        let frame = make_frame("chunk", &payload);
        let mut buf = Vec::new();
        aws_smithy_eventstream::frame::write_message_to(&frame, &mut buf).unwrap();
        let prelude_only = Bytes::copy_from_slice(&buf[..12]);

        // Stream yields the prelude bytes once, then EOF.
        let byte_stream = futures::stream::iter(vec![Ok(prelude_only)]);
        let mut chunks = invoke_stream("test-bedrock".to_string(), byte_stream);

        let mut saw_truncation = false;
        while let Some(item) = chunks.next().await {
            match item {
                Ok(_) => panic!("expected truncation error, got Ok"),
                Err(Error::Streaming(msg)) => {
                    assert!(
                        msg.contains("truncated") && msg.contains("prelude"),
                        "expected prelude-truncation message, got: {msg}"
                    );
                    saw_truncation = true;
                }
                Err(other) => panic!("expected Streaming error, got: {other:?}"),
            }
        }
        assert!(
            saw_truncation,
            "stream closed cleanly after prelude-only EOF -- circuit breaker would record success on an unhealthy upstream"
        );
    }

    /// Multi-frame test: two consecutive frames where frame 1 is
    /// split at byte 12 and frame 2 arrives intact. Verifies the
    /// `smithy_has_prelude_buffered` flag transitions correctly:
    /// false -> true (after frame 1 Incomplete + drain) -> false
    /// (after frame 1 Complete, smithy resets) -> false (frame 2
    /// completes in one step, no Incomplete in between).
    #[tokio::test]
    async fn two_frame_stream_flag_lifecycle() {
        let make_chunk_bytes = |type_str: &str| -> Vec<u8> {
            let inner = format!(r#"{{"type":"{type_str}"}}"#);
            let b64 = B64_STANDARD.encode(inner.as_bytes());
            let payload = format!(r#"{{"bytes":"{b64}"}}"#);
            let frame = make_frame("chunk", &payload);
            let mut buf = Vec::new();
            aws_smithy_eventstream::frame::write_message_to(&frame, &mut buf).unwrap();
            buf
        };

        let frame1 = make_chunk_bytes("ping");
        let frame2 = make_chunk_bytes("ping");

        // Frame 1 split at 12; frame 2 in one chunk on top.
        let (head1, tail1) = frame1.split_at(12);
        let mut combined_tail: Vec<u8> = tail1.to_vec();
        combined_tail.extend_from_slice(&frame2);
        combined_tail.extend_from_slice(&message_stop_bytes());

        let byte_stream = futures::stream::iter(vec![
            Ok(Bytes::copy_from_slice(head1)),
            Ok(Bytes::from(combined_tail)),
        ]);
        let mut chunks = invoke_stream("test-bedrock".to_string(), byte_stream);

        // Both frames are pings -> sse_state yields no ChatChunks.
        // The test passes if the stream completes without error.
        while let Some(item) = chunks.next().await {
            if let Err(e) = item {
                panic!("two-frame stream errored unexpectedly: {e:?}");
            }
        }
    }

    /// A multi-byte UTF-8 sequence in a chunk payload that happens
    /// to be invalid (split across frames in real life, or just a
    /// bad byte) must NOT kill the stream. Strict
    /// `std::str::from_utf8` would surface as `Streaming("not valid
    /// utf-8")` and terminate. Lossy decoding inserts U+FFFD and
    /// the chunk continues.
    #[tokio::test]
    async fn lossy_utf8_in_chunk_payload_does_not_fail_stream() {
        // Build inner SSE event with a bare 0xFE byte (invalid UTF-8
        // start byte) embedded in a text delta.
        let mut inner = b"{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"hi"
            .to_vec();
        inner.push(0xFE); // invalid UTF-8 start byte
        inner.extend_from_slice(b"\"}}");

        let b64 = B64_STANDARD.encode(&inner);
        let payload = format!(r#"{{"bytes":"{b64}"}}"#);
        let frame = make_frame("chunk", &payload);
        let mut buf = Vec::new();
        aws_smithy_eventstream::frame::write_message_to(&frame, &mut buf).unwrap();
        buf.extend_from_slice(&message_stop_bytes());

        let byte_stream = futures::stream::iter(vec![Ok(Bytes::from(buf))]);
        let mut chunks = invoke_stream("test-bedrock".to_string(), byte_stream);

        // The lossy decode replaces 0xFE with U+FFFD; the resulting
        // string is valid JSON wrapping a text delta, so the stream
        // yields a chunk (not an error).
        while let Some(item) = chunks.next().await {
            match item {
                Ok(_) => {}
                Err(e) => panic!("regression: stream errored on lossy-utf8 payload: {e:?}"),
            }
        }
    }

    /// A chunk frame whose payload is malformed JSON would be
    /// stream-fatal. Now it emits a per-frame WARN and skips the
    /// frame, returning `Ok(None)` from `handle_invoke_frame`.
    #[test]
    fn malformed_chunk_json_skips_via_handle_invoke_frame() {
        // Direct unit test of handle_invoke_frame -- exercising the
        // chunk arm's skip path.
        let mut sse_state = SseState::default();
        // Payload that's not a JSON object at all.
        let res = handle_invoke_frame(
            "test-bedrock",
            make_frame("chunk", "not even close to json"),
            &mut sse_state,
            &mut invoke_completion(),
            &mut false,
        );
        match res {
            Ok(None) => {} // expected
            Ok(Some(_)) => panic!("malformed chunk should skip, not yield"),
            Err(e) => {
                panic!("regression: malformed chunk JSON returned Err instead of Ok(None): {e:?}")
            }
        }
    }

    /// A bad-CRC frame mid-stream ends the Invoke stream with a
    /// client-visible streaming error. The text delta before it is
    /// emitted; the identically shaped delta after it never is.
    #[tokio::test]
    async fn malformed_frame_ends_stream_with_error() {
        let text_frame = |text: &str| -> Vec<u8> {
            let inner = format!(
                r#"{{"type":"content_block_delta","index":0,"delta":{{"type":"text_delta","text":"{text}"}}}}"#
            );
            let b64 = B64_STANDARD.encode(inner.as_bytes());
            let payload = format!(r#"{{"bytes":"{b64}"}}"#);
            let mut buf = Vec::new();
            aws_smithy_eventstream::frame::write_message_to(
                &make_frame("chunk", &payload),
                &mut buf,
            )
            .unwrap();
            buf
        };
        let mut bad = text_frame("lost");
        let n = bad.len();
        bad[n - 4] ^= 0xFF;
        bad[n - 3] ^= 0xFF;

        let mut wire = text_frame("before");
        wire.extend_from_slice(&bad);
        wire.extend_from_slice(&text_frame("after"));
        let byte_stream = futures::stream::iter(vec![Ok(Bytes::from(wire))]);
        let items: Vec<_> = invoke_stream("test-bedrock".to_string(), byte_stream)
            .collect()
            .await;

        let texts: Vec<String> = items
            .iter()
            .filter_map(|i| i.as_ref().ok())
            .filter_map(|c| c.choices.first()?.delta.content.clone())
            .collect();
        assert_eq!(texts, vec!["before".to_string()], "items: {items:?}");
        match items.last() {
            Some(Err(Error::Streaming(msg))) => {
                assert!(msg.contains("frame decode failed"), "got: {msg}");
            }
            other => panic!("stream must end with a decode error; got {other:?}"),
        }
    }

    const TEXT_START: &str =
        r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#;
    const TEXT_BEFORE: &str =
        r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"before"}}"#;
    const MESSAGE_DELTA: &str = r#"{"type":"message_delta","delta":{"stop_reason":"end_turn","stop_sequence":null},"usage":{"output_tokens":1}}"#;

    async fn decode_invoke(inner_events: &[&str]) -> Vec<Result<ChatChunk>> {
        let wire: Vec<u8> = inner_events.iter().flat_map(|e| chunk_bytes(e)).collect();
        let byte_stream = futures::stream::iter(vec![Ok(Bytes::from(wire))]);
        invoke_stream("test-bedrock".to_string(), byte_stream)
            .collect()
            .await
    }

    fn texts(items: &[Result<ChatChunk>]) -> Vec<String> {
        items
            .iter()
            .filter_map(|i| i.as_ref().ok())
            .filter_map(|c| c.choices.first()?.delta.content.clone())
            .collect()
    }

    fn assert_ends_with_one_missing_terminal(items: &[Result<ChatChunk>]) {
        let errs: Vec<_> = items.iter().filter(|i| i.is_err()).collect();
        assert_eq!(errs.len(), 1, "exactly one error; items: {items:?}");
        match items.last() {
            Some(Err(Error::Upstream {
                provider,
                status,
                body,
                ..
            })) => {
                assert_eq!(provider, "test-bedrock");
                assert_eq!(*status, 0);
                assert_eq!(
                    body,
                    "bedrock-invoke: stream ended without a terminal event"
                );
            }
            other => panic!("stream must end with the missing-terminal error; got {other:?}"),
        }
    }

    /// A clean close after content but before the inner `message_stop`
    /// emits the content, then ends with exactly one missing-terminal
    /// error. `message_delta` carries the stop reason yet is not terminal.
    #[tokio::test]
    async fn invoke_stream_cut_after_content_emits_content_then_one_error() {
        let items = decode_invoke(&[TEXT_START, TEXT_BEFORE, MESSAGE_DELTA]).await;

        assert_eq!(
            texts(&items),
            vec!["before".to_string()],
            "items: {items:?}"
        );
        assert_ends_with_one_missing_terminal(&items);
    }

    /// A clean close before any content is the same missing-terminal error.
    #[tokio::test]
    async fn invoke_stream_cut_before_content_is_one_error() {
        let items = decode_invoke(&[r#"{"type":"ping"}"#]).await;

        assert_eq!(items.len(), 1, "items: {items:?}");
        assert_ends_with_one_missing_terminal(&items);
    }

    /// A close after a frame that could not be read is still a cut stream for
    /// routing, and names the frame's fault.
    #[tokio::test]
    async fn invoke_stream_cut_after_an_unreadable_frame_is_a_network_error() {
        use routectl_core::failure_class::{FailureClass, classify};

        let mut wire = Vec::new();
        let unreadable = make_frame("chunk", r#"{"other":1}"#);
        aws_smithy_eventstream::frame::write_message_to(&unreadable, &mut wire).expect("encode");
        let byte_stream = futures::stream::iter(vec![Ok(Bytes::from(wire))]);

        let items: Vec<_> = invoke_stream("test-bedrock".to_string(), byte_stream)
            .collect()
            .await;

        assert_ends_with_one_missing_terminal(&items);
        let err = items[0].as_ref().expect_err("the only item");
        assert_eq!(classify(err, None).class, FailureClass::NetworkError);
        assert_eq!(
            err.reply_defect().map(ToString::to_string).as_deref(),
            Some("unreadable last frame")
        );
    }

    /// Positive control for the rows above: the same stream closed by
    /// `message_stop` ends without an error.
    #[tokio::test]
    async fn invoke_stream_closed_by_message_stop_ends_cleanly() {
        let items = decode_invoke(&[
            TEXT_START,
            TEXT_BEFORE,
            MESSAGE_DELTA,
            r#"{"type":"message_stop"}"#,
        ])
        .await;

        assert_eq!(
            texts(&items),
            vec!["before".to_string()],
            "items: {items:?}"
        );
        assert!(items.iter().all(Result::is_ok), "items: {items:?}");
    }

    /// End-to-end through the real wire encoding: a content frame followed
    /// by a protocol-shaped throttle exception must surface the 429 to the
    /// consumer. The stream's terminal item being an `Err` is what makes
    /// the router's breaker accounting debit the seat instead of recording
    /// success on a truncated response.
    #[tokio::test]
    async fn mid_stream_exception_frame_terminates_stream_with_error() {
        let inner = r#"{"type":"ping"}"#;
        let b64 = B64_STANDARD.encode(inner.as_bytes());
        let payload = format!(r#"{{"bytes":"{b64}"}}"#);

        let encode = |frame: &Message| -> Vec<u8> {
            let mut buf = Vec::new();
            aws_smithy_eventstream::frame::write_message_to(frame, &mut buf)
                .expect("encode eventstream frame");
            buf
        };
        let mut wire = encode(&make_frame("chunk", &payload));
        wire.extend_from_slice(&encode(&make_exception_frame(
            "throttlingException",
            r#"{"message":"slow down"}"#,
        )));

        let byte_stream = futures::stream::iter(vec![Ok(Bytes::from(wire))]);
        let mut chunks = invoke_stream("test-bedrock".to_string(), byte_stream);

        let mut last_err = None;
        while let Some(item) = chunks.next().await {
            if let Err(e) = item {
                last_err = Some(e);
            }
        }
        match last_err {
            Some(Error::Upstream { status, body, .. }) => {
                assert_eq!(status, 429);
                assert!(body.contains("slow down"), "body: {body}");
            }
            other => panic!(
                "mid-stream throttle must terminate the stream with a 429; \
                 got {other:?}"
            ),
        }
    }
}

#[cfg(test)]
#[path = "eventstream_opening_usage_tests.rs"]
mod eventstream_opening_usage_tests;

#[cfg(test)]
#[path = "eventstream_vendor_origin_tests.rs"]
mod eventstream_vendor_origin_tests;

#[cfg(test)]
#[path = "eventstream_reply_members_tests.rs"]
mod eventstream_reply_members_tests;
