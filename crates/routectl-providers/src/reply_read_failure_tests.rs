//! What each lane notes on the request's slot about reading a streamed reply,
//! through the real `stream()` against a mock upstream: an event routectl
//! cannot parse is noted, and a cut stream, a stop of routectl's own, an error
//! the provider reports and a healthy stream are not.

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use futures::stream::BoxStream;
use routectl_core::{
    ChatChunk, ChatRequest, Error, Provider, ReplyReadFailure, RequestObservation, Result,
    StreamFailureKind,
};
use serde_json::{Value, json};

use super::stream_terminal_observation_tests::{
    PROVIDER_ID, anthropic_events, anthropic_provider, bedrock_provider, compat_chunk, drain,
    frame, open_anthropic_body, open_bedrock_body, open_compat_body, open_gemini_body,
    open_responses_body, request, responses_events, responses_provider, responses_provider_at, sse,
};
use crate::bedrock::BedrockApiShape;
use crate::gemini::{GeminiConfig, GeminiProvider};
use crate::openai_compat::{OpenAiCompatConfig, OpenAiCompatProvider};

const BAD_LINE: &[u8] = b"data: {\"type\":\n\n";
const BAD_BYTES: &[u8] = b"data: \xff\xff\n\n";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Lane {
    Anthropic,
    Responses,
    Compat,
    Gemini,
    Invoke,
    Converse,
}

impl Lane {
    async fn open(self, req: ChatRequest, body: Vec<u8>) -> BoxStream<'static, Result<ChatChunk>> {
        match self {
            Self::Anthropic => open_anthropic_body(req, body).await,
            Self::Responses => open_responses_body(req, body).await,
            Self::Compat => open_compat_body(req, body).await,
            Self::Gemini => open_gemini_body(req, body).await,
            Self::Invoke => open_bedrock_body(BedrockApiShape::Invoke, req, body).await,
            Self::Converse => open_bedrock_body(BedrockApiShape::Converse, req, body).await,
        }
    }

    /// Some of a healthy stream, without its end.
    fn opening(self) -> Vec<u8> {
        match self {
            Self::Anthropic => sse(&anthropic_events(false)),
            Self::Responses => sse(&responses_events(false)),
            Self::Compat => sse(&[compat_chunk(
                &json!({"role": "assistant", "content": "hello"}),
                None,
            )]),
            Self::Gemini => sse(&[json!({"candidates": [{
                "content": {"parts": [{"text": "hello"}], "role": "model"}, "index": 0
            }]})]),
            Self::Invoke => anthropic_events(false).iter().flat_map(chunk).collect(),
            Self::Converse => [
                frame("messageStart", r#"{"role":"assistant"}"#),
                frame(
                    "contentBlockDelta",
                    r#"{"contentBlockIndex":0,"delta":{"text":"hello"}}"#,
                ),
            ]
            .concat(),
        }
    }
}

/// An Invoke frame around one Messages event.
fn chunk(event: &Value) -> Vec<u8> {
    let bytes = B64.encode(event.to_string().as_bytes());
    frame("chunk", &json!({ "bytes": bytes }).to_string())
}

/// `frame` with one payload byte changed, so its checksum no longer fits.
fn corrupted(mut frame: Vec<u8>) -> Vec<u8> {
    let at = frame.len() - 6;
    frame[at] ^= 0xff;
    frame
}

/// Eight bytes that announce a frame of 64 MiB.
fn oversized_prelude() -> Vec<u8> {
    let mut bytes = (64_u32 * 1024 * 1024).to_be_bytes().to_vec();
    bytes.extend_from_slice(&[0; 8]);
    bytes
}

struct Row {
    name: &'static str,
    lane: Lane,
    /// What follows the opening.
    then: Vec<u8>,
    noted: Option<ReplyReadFailure>,
}

const fn row(
    name: &'static str,
    lane: Lane,
    then: Vec<u8>,
    noted: Option<ReplyReadFailure>,
) -> Row {
    Row {
        name,
        lane,
        then,
        noted,
    }
}

fn unreadable_rows() -> Vec<Row> {
    let unreadable = Some(ReplyReadFailure::Unreadable);
    let invoke = |payload: &str| frame("chunk", payload);
    vec![
        row("messages", Lane::Anthropic, BAD_LINE.to_vec(), unreadable),
        row("responses", Lane::Responses, BAD_LINE.to_vec(), unreadable),
        row(
            "responses end without a reply",
            Lane::Responses,
            sse(&[json!({"type": "response.completed"})]),
            unreadable,
        ),
        row("chat", Lane::Compat, BAD_LINE.to_vec(), unreadable),
        row(
            "chat chunk of another shape",
            Lane::Compat,
            sse(&[json!({"id": "c", "model": "m", "choices": "none"})]),
            unreadable,
        ),
        row("gemini", Lane::Gemini, BAD_LINE.to_vec(), unreadable),
        row(
            "gemini event of another shape",
            Lane::Gemini,
            sse(&[json!({"candidates": "none"})]),
            unreadable,
        ),
        row(
            "anthropic bytes that are not UTF-8",
            Lane::Anthropic,
            BAD_BYTES.to_vec(),
            unreadable,
        ),
        row(
            "responses bytes that are not UTF-8",
            Lane::Responses,
            BAD_BYTES.to_vec(),
            unreadable,
        ),
        row(
            "compat bytes that are not UTF-8",
            Lane::Compat,
            BAD_BYTES.to_vec(),
            unreadable,
        ),
        row(
            "gemini bytes that are not UTF-8",
            Lane::Gemini,
            BAD_BYTES.to_vec(),
            unreadable,
        ),
        row(
            "invoke frame",
            Lane::Invoke,
            corrupted(chunk(&json!({"type": "ping"}))),
            unreadable,
        ),
        row(
            "invoke payload",
            Lane::Invoke,
            invoke("{\"bytes\":"),
            unreadable,
        ),
        row(
            "invoke payload without bytes",
            Lane::Invoke,
            invoke("{}"),
            unreadable,
        ),
        row(
            "invoke base64",
            Lane::Invoke,
            invoke(r#"{"bytes":"%%%"}"#),
            unreadable,
        ),
        row(
            "invoke event",
            Lane::Invoke,
            invoke(&json!({"bytes": B64.encode("{\"type\":")}).to_string()),
            unreadable,
        ),
        row(
            "converse payload",
            Lane::Converse,
            frame("contentBlockDelta", "{\"contentBlockIndex\":"),
            unreadable,
        ),
        row(
            "converse frame",
            Lane::Converse,
            corrupted(frame("messageStop", r#"{"stopReason":"end_turn"}"#)),
            unreadable,
        ),
    ]
}

fn other_rows() -> Vec<Row> {
    let too_long = "x".repeat(2 * 1024 * 1024);
    vec![
        row("messages cut", Lane::Anthropic, Vec::new(), None),
        row("responses cut", Lane::Responses, Vec::new(), None),
        row("chat cut", Lane::Compat, Vec::new(), None),
        row("gemini cut", Lane::Gemini, Vec::new(), None),
        row("invoke cut", Lane::Invoke, Vec::new(), None),
        row("converse cut", Lane::Converse, Vec::new(), None),
        row(
            "cut inside a character",
            Lane::Anthropic,
            b"data: \xe2\x82".to_vec(),
            Some(ReplyReadFailure::Interrupted),
        ),
        row(
            "cut inside a frame",
            Lane::Invoke,
            chunk(&json!({"type": "ping"}))[..20].to_vec(),
            Some(ReplyReadFailure::Interrupted),
        ),
        row(
            "cut inside a frame after one that did not parse",
            Lane::Invoke,
            [
                frame("chunk", "{}"),
                chunk(&json!({"type": "ping"}))[..20].to_vec(),
            ]
            .concat(),
            Some(ReplyReadFailure::Interrupted),
        ),
        row(
            "frame over the cap",
            Lane::Invoke,
            oversized_prelude(),
            None,
        ),
        row(
            "chat call without an index",
            Lane::Compat,
            sse(&[compat_chunk(
                &json!({"tool_calls": [{"function": {"name": "f", "arguments": ""}}]}),
                None,
            )]),
            None,
        ),
        row(
            "chat error event",
            Lane::Compat,
            sse(&[json!({"error": {"message": "busy", "code": 503}})]),
            None,
        ),
        row(
            "gemini error event",
            Lane::Gemini,
            sse(&[json!({"error": {"message": "busy", "code": 503, "status": "UNAVAILABLE"}})]),
            None,
        ),
        row(
            "a line that does not parse after the provider's own error",
            Lane::Responses,
            [
                sse(&[json!({"type": "error", "code": "server_error", "message": "busy"})]),
                BAD_LINE.to_vec(),
            ]
            .concat(),
            None,
        ),
        row(
            "carried event over the cap",
            Lane::Anthropic,
            sse(&[json!({"type": "new_event", "text": too_long})]),
            None,
        ),
    ]
}

/// The error the stream of `items` ends in.
fn end_of(items: &[Result<ChatChunk>]) -> &Error {
    let Some(Err(error)) = items.last() else {
        panic!("the stream ends in an error: {items:?}");
    };
    error
}

/// `error` failed as `kind`, and only a refused chunk is an unreadable reply: a
/// stream that was cut is not.
fn assert_failed_as(error: &Error, kind: StreamFailureKind, case: &str) {
    assert_eq!(error.stream_failure_kind(), kind, "{case}");
    let is_unreadable = kind == StreamFailureKind::RejectedChunk;
    assert_eq!(error.is_unreadable_reply(), is_unreadable, "{case}");
}

async fn noted_after(row: Row) -> (Option<ReplyReadFailure>, Vec<Result<ChatChunk>>) {
    let slot = RequestObservation::new();
    let mut req = request(&slot);
    // A client of the lane's own dialect, whose unknown events are carried.
    req.routectl_internal.provenance = match row.lane {
        Lane::Anthropic => routectl_core::RequestProvenance::AnthropicIngress,
        _ => routectl_core::RequestProvenance::Library,
    };
    let body = [row.lane.opening(), row.then].concat();
    let items = drain(row.lane.open(req, body).await).await;
    (slot.snapshot().reply_read_failure, items)
}

#[tokio::test(flavor = "current_thread")]
async fn an_event_that_does_not_parse_is_noted_on_every_lane() {
    for row in unreadable_rows() {
        let (name, expected) = (row.name, row.noted);

        let (noted, items) = noted_after(row).await;

        assert_eq!(noted, expected, "{name}");
        assert_failed_as(end_of(&items), StreamFailureKind::RejectedChunk, name);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_cut_a_stop_and_a_provider_error_are_not_unreadable() {
    for row in other_rows() {
        let (name, expected) = (row.name, row.noted);

        let (noted, items) = noted_after(row).await;

        assert_eq!(noted, expected, "{name}");
        let kind = if name.contains("cut") {
            StreamFailureKind::ConnectionCut
        } else if name.contains("error") {
            StreamFailureKind::ProviderError
        } else if name.contains("without an index") {
            StreamFailureKind::RejectedChunk
        } else {
            StreamFailureKind::Other
        };
        assert_failed_as(end_of(&items), kind, name);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_whole_answer_read_from_a_responses_stream_notes_what_does_not_parse() {
    let unreadable = Some(ReplyReadFailure::Unreadable);
    let rows = [
        ("line", BAD_LINE.to_vec(), unreadable),
        ("bytes", BAD_BYTES.to_vec(), unreadable),
        (
            "end without a reply",
            sse(&[json!({"type": "response.completed"})]),
            unreadable,
        ),
        ("cut", Vec::new(), None),
    ];
    for (name, then, expected) in rows {
        let slot = RequestObservation::new();
        let body = [sse(&responses_events(false)), then].concat();
        let (_server, provider) = responses_provider(body).await;

        let answer = provider.complete(request(&slot)).await;

        assert!(
            matches!(
                answer,
                Err(Error::Upstream { status: 0, .. } | Error::Streaming(_))
            ),
            "{name}: {answer:?}"
        );
        assert_eq!(slot.snapshot().reply_read_failure, expected, "{name}");
        let error = answer.expect_err("matched above");
        assert_eq!(error.is_unreadable_reply(), expected.is_some(), "{name}");
    }
}

/// The lanes that read a whole reply as one body.
const WHOLE_LANES: [Lane; 5] = [
    Lane::Anthropic,
    Lane::Compat,
    Lane::Gemini,
    Lane::Invoke,
    Lane::Converse,
];

async fn provider_at(lane: Lane, base: &str) -> Box<dyn Provider> {
    match lane {
        Lane::Anthropic => Box::new(anthropic_provider(base)),
        Lane::Compat => Box::new(OpenAiCompatProvider::new(OpenAiCompatConfig::new(
            PROVIDER_ID,
            base,
            "test-key",
        ))),
        Lane::Gemini => {
            let mut cfg = GeminiConfig::new(PROVIDER_ID, "test-key");
            cfg.base_url = base.into();
            Box::new(GeminiProvider::new(cfg))
        }
        Lane::Invoke => Box::new(bedrock_provider(BedrockApiShape::Invoke, base).await),
        Lane::Converse => Box::new(bedrock_provider(BedrockApiShape::Converse, base).await),
        Lane::Responses => Box::new(responses_provider_at(base)),
    }
}

/// A 200 whose head announces `declared` bytes and that ends after `body`.
fn reply(declared: usize, body: &str) -> Vec<u8> {
    format!(
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {declared}\r\n\
         connection: close\r\n\r\n{body}"
    )
    .into_bytes()
}

#[tokio::test(flavor = "current_thread")]
async fn a_whole_reply_notes_a_connection_lost_and_a_body_that_is_not_json_apart() {
    let half = "{\"id\":";
    let rows = [
        ("reset", half.len() + 100, ReplyReadFailure::Interrupted),
        ("not JSON", half.len(), ReplyReadFailure::Unreadable),
    ];
    for lane in WHOLE_LANES {
        for (name, declared, expected) in rows {
            let server =
                routectl_testkit::ClosingServer::start(move |_| reply(declared, half)).await;
            let slot = RequestObservation::new();
            let mut req = request(&slot);
            req.stream = None;

            let answer = provider_at(lane, &server.uri()).await.complete(req).await;

            let is_unreadable = answer.as_ref().is_err_and(Error::is_unreadable_reply);
            assert!(answer.is_err(), "{lane:?} {name}");
            assert_eq!(
                is_unreadable,
                expected == ReplyReadFailure::Unreadable,
                "{lane:?} {name}"
            );
            // A body the class already names needs no note of its own.
            let noted = slot.snapshot().reply_read_failure;
            let named_by_class = matches!(answer, Err(Error::NormalizeResponse(..)));
            match expected {
                ReplyReadFailure::Interrupted => assert_eq!(noted, Some(expected), "{lane:?}"),
                ReplyReadFailure::Unreadable => assert!(
                    noted == Some(expected) || (noted.is_none() && named_by_class),
                    "{lane:?} {name}: {noted:?} {answer:?}"
                ),
            }
        }
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_stream_whose_connection_is_lost_is_noted_as_interrupted() {
    for lane in [Lane::Anthropic, Lane::Invoke, Lane::Converse] {
        // One chunk of a chunked body, and then no end.
        let mut wire = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\
             transfer-encoding: chunked\r\n\r\n{:x}\r\n",
            lane.opening().len()
        )
        .into_bytes();
        wire.extend(lane.opening());
        wire.extend(b"\r\n");
        let server = routectl_testkit::ClosingServer::start(move |_| wire.clone()).await;
        let provider = provider_at(lane, &server.uri()).await;
        let slot = RequestObservation::new();

        let items = drain(provider.stream(request(&slot)).await.expect("a stream")).await;

        assert!(items.last().is_some_and(Result::is_err), "{lane:?}");
        assert_eq!(
            slot.snapshot().reply_read_failure,
            Some(ReplyReadFailure::Interrupted),
            "{lane:?}"
        );
    }
}

/// The lanes whose wire is a text event stream.
const EVENT_STREAM_LANES: [Lane; 4] =
    [Lane::Anthropic, Lane::Responses, Lane::Compat, Lane::Gemini];

/// The end of a healthy stream on `lane`, after its opening.
fn closing(lane: Lane) -> Vec<u8> {
    let after = |opening: usize, whole: &[Value]| sse(&whole[opening..]);
    match lane {
        Lane::Anthropic => after(anthropic_events(false).len(), &anthropic_events(true)),
        Lane::Responses => after(responses_events(false).len(), &responses_events(true)),
        Lane::Compat => [
            sse(&[compat_chunk(&json!({}), Some("stop"))]),
            b"data: [DONE]\n\n".to_vec(),
        ]
        .concat(),
        Lane::Gemini => sse(&[json!({"candidates": [{
            "content": {"parts": [], "role": "model"}, "finishReason": "STOP", "index": 0
        }]})]),
        Lane::Invoke | Lane::Converse => unreachable!("not a text event stream"),
    }
}

/// A stream's last line without its line ending, and how the stream failed.
const UNFINISHED_LINES: [(&str, &[u8], StreamFailureKind); 3] = [
    (
        "plain text",
        b"data: {\"type",
        StreamFailureKind::ConnectionCut,
    ),
    (
        "a byte that is not UTF-8",
        b"data: \xff",
        StreamFailureKind::RejectedChunk,
    ),
    (
        "a character not finished",
        b"data: \xe2\x82",
        StreamFailureKind::ConnectionCut,
    ),
];

/// An event whose field name holds a byte that is not UTF-8.
const BAD_NAME: &[u8] = b"da\xffta: {}\n\n";

fn text_of(items: &[Result<ChatChunk>]) -> String {
    let chunks = items.iter().flatten();
    chunks
        .flat_map(|chunk| &chunk.choices)
        .filter_map(|choice| choice.delta.content.as_deref())
        .collect()
}

#[tokio::test(flavor = "current_thread")]
async fn a_stream_that_stops_in_an_unfinished_line_is_never_whole() {
    for lane in EVENT_STREAM_LANES {
        for (name, line, failure) in UNFINISHED_LINES {
            tokio::task::yield_now().await;
            let slot = RequestObservation::new();
            let body = [lane.opening(), line.to_vec()].concat();

            let items = drain(lane.open(request(&slot), body).await).await;

            assert!(!text_of(&items).is_empty(), "{lane:?}, {name}: the text");
            assert_failed_as(end_of(&items), failure, &format!("{lane:?}, {name}"));
        }
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_whole_answer_is_never_made_of_a_responses_stream_that_did_not_finish() {
    let rejected = StreamFailureKind::RejectedChunk;
    let damaged = [BAD_NAME, &closing(Lane::Responses)].concat();
    let rows = UNFINISHED_LINES
        .map(|(name, line, failure)| (name, line.to_vec(), failure))
        .into_iter()
        .chain([("a field name that is not UTF-8", damaged, rejected)]);
    for (name, rest, failure) in rows {
        tokio::task::yield_now().await;
        let slot = RequestObservation::new();
        let body = [Lane::Responses.opening(), rest].concat();
        let (_server, provider) = responses_provider(body).await;

        let answer = provider.complete(request(&slot)).await;

        assert_failed_as(&answer.expect_err(name), failure, name);
    }
}

/// `data: [DONE]` ends a Chat reply before anything after it is read, so the
/// closing event of that lane here is its `finish_reason`.
#[tokio::test(flavor = "current_thread")]
async fn a_byte_that_is_not_utf8_ends_the_stream_wherever_it_is() {
    for lane in EVENT_STREAM_LANES {
        let closed = match lane {
            Lane::Compat => sse(&[compat_chunk(&json!({}), Some("stop"))]),
            _ => closing(lane),
        };
        let rows = [
            ("a field name", [BAD_NAME, &closing(lane)].concat()),
            ("a comment", [b": \xff\n\n", &closing(lane)[..]].concat()),
            ("after the closing event", [&closed[..], b"\xff"].concat()),
        ];
        for (name, rest) in rows {
            tokio::task::yield_now().await;
            let slot = RequestObservation::new();
            let body = [lane.opening(), rest].concat();

            let items = drain(lane.open(request(&slot), body).await).await;

            assert!(!text_of(&items).is_empty(), "{lane:?}, {name}: the text");
            let case = format!("{lane:?}, {name}");
            assert_failed_as(end_of(&items), StreamFailureKind::RejectedChunk, &case);
        }
    }
}

/// A `finish_reason` ends a Chat reply without `[DONE]`, so plain text in a
/// line that is never finished after it takes nothing from the reply. Usage
/// that did not arrive before that line is absent, not zero.
#[tokio::test(flavor = "current_thread")]
async fn a_chat_stream_that_stops_after_its_finish_reason_is_whole_after_plain_text_alone() {
    let finish = sse(&[compat_chunk(&json!({}), Some("stop"))]);
    let usage = sse(&[
        json!({"id": "c1", "model": "m", "created": 1, "choices": [],
        "usage": {"prompt_tokens": 3, "completion_tokens": 2, "total_tokens": 5}}),
    ]);
    for (at, (name, line, failure)) in UNFINISHED_LINES.into_iter().enumerate() {
        let failure = (at > 0).then_some(failure);
        for (sent, figures) in [(&[][..], None), (&usage[..], Some((Some(3), Some(2))))] {
            tokio::task::yield_now().await;
            let slot = RequestObservation::new();
            let body = [&Lane::Compat.opening(), &finish[..], sent, line].concat();

            let items = drain(open_compat_body(request(&slot), body).await).await;

            assert_eq!(text_of(&items), "hello", "{name}");
            let failed = items.last().and_then(|item| item.as_ref().err());
            assert_eq!(failed.map(Error::stream_failure_kind), failure, "{name}");
            let mut reported = items.iter().flatten().filter_map(|c| c.usage.as_ref());
            let read = reported
                .next()
                .map(|u| (u.prompt_tokens, u.completion_tokens));
            assert_eq!(read, figures, "{name}: usage");
        }
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_first_line_that_is_not_utf8_is_a_refused_chunk() {
    for lane in EVENT_STREAM_LANES {
        tokio::task::yield_now().await;
        let slot = RequestObservation::new();

        let items = drain(lane.open(request(&slot), BAD_BYTES.to_vec()).await).await;

        assert_eq!(items.len(), 1, "{lane:?}: {items:?}");
        let case = format!("{lane:?}");
        assert_failed_as(end_of(&items), StreamFailureKind::RejectedChunk, &case);
    }
}

/// `body` sent as one HTTP chunk per part, split at each of `at`.
fn in_chunks(body: &[u8], at: &[usize]) -> Vec<u8> {
    let mut wire = b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\
        transfer-encoding: chunked\r\nconnection: close\r\n\r\n"
        .to_vec();
    let bounds: Vec<usize> = [&[0], at, &[body.len()]].concat();
    for part in bounds.windows(2).map(|edge| &body[edge[0]..edge[1]]) {
        wire.extend(format!("{:x}\r\n", part.len()).bytes());
        wire.extend(part);
        wire.extend(b"\r\n");
    }
    wire.extend(b"0\r\n\r\n");
    wire
}

/// What a client of `lane` reads from `wire`: the text of the stream, and of
/// the whole answer on the lane that reads one from a stream.
async fn texts_read(lane: Lane, wire: Vec<u8>) -> Vec<String> {
    let server = routectl_testkit::ClosingServer::start(move |_| wire.clone()).await;
    let provider = provider_at(lane, &server.uri()).await;
    let slot = RequestObservation::new();

    let items = drain(provider.stream(request(&slot)).await.expect("a stream")).await;

    assert!(items.iter().all(Result::is_ok), "{lane:?}: {items:?}");
    let mut texts = vec![text_of(&items)];
    if lane == Lane::Responses {
        let answer = provider.complete(request(&slot)).await.expect("an answer");
        texts.push(format!("{:?}", answer.choices[0].message.content));
    }
    texts
}

#[tokio::test(flavor = "current_thread")]
async fn a_leading_byte_order_mark_is_not_part_of_the_reply() {
    for lane in EVENT_STREAM_LANES {
        let plain = [lane.opening(), closing(lane)].concat();
        let marked = ["\u{feff}".as_bytes(), &plain].concat();
        let expected = texts_read(lane, in_chunks(&plain, &[])).await;
        assert!(!expected[0].is_empty(), "{lane:?}: a reply with text");
        for at in [&[][..], &[1], &[2], &[1, 2], &[1, 2, 3]] {
            tokio::task::yield_now().await;

            let read = texts_read(lane, in_chunks(&marked, at)).await;

            assert_eq!(read, expected, "{lane:?}, split at {at:?}");
        }
    }
}

/// `body` with each of its line feeds a bare carriage return.
fn with_bare_cr(body: &[u8]) -> Vec<u8> {
    let ended = |byte: &u8| if *byte == b'\n' { b'\r' } else { *byte };
    body.iter().map(ended).collect()
}

#[tokio::test(flavor = "current_thread")]
async fn a_stream_with_bare_carriage_returns_is_read_to_its_closing_event() {
    for lane in EVENT_STREAM_LANES {
        let plain = [lane.opening(), closing(lane)].concat();
        let expected = texts_read(lane, in_chunks(&plain, &[])).await;
        let body = with_bare_cr(&plain);
        let every_byte: Vec<usize> = (1..body.len()).collect();
        for at in [&[][..], &every_byte] {
            tokio::task::yield_now().await;

            let read = texts_read(lane, in_chunks(&body, at)).await;

            assert_eq!(read, expected, "{lane:?}, {} splits", at.len());
        }
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_stream_with_bare_carriage_returns_and_no_closing_event_is_cut() {
    for lane in EVENT_STREAM_LANES {
        let body = with_bare_cr(&lane.opening());
        let every_byte: Vec<usize> = (1..body.len()).collect();
        for at in [&[][..], &every_byte] {
            tokio::task::yield_now().await;
            let wire = in_chunks(&body, at);
            let server = routectl_testkit::ClosingServer::start(move |_| wire.clone()).await;
            let provider = provider_at(lane, &server.uri()).await;
            let slot = RequestObservation::new();

            let items = drain(provider.stream(request(&slot)).await.expect("a stream")).await;

            let cut = StreamFailureKind::ConnectionCut;
            let case = format!("{lane:?}, {} splits", at.len());
            assert_failed_as(end_of(&items), cut, &case);
            if lane == Lane::Responses {
                let answer = provider.complete(request(&slot)).await;
                assert_failed_as(&answer.expect_err("a whole answer"), cut, &case);
            }
        }
    }
}
