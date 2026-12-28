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
    open_responses_body, request, responses_events, responses_provider, sse,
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

/// How a stream that ends in the error of `items` failed.
fn kind_of_end(items: &[Result<ChatChunk>]) -> StreamFailureKind {
    let Some(Err(error)) = items.last() else {
        panic!("the stream ends in an error: {items:?}");
    };
    error.stream_failure_kind()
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
        assert_eq!(
            kind_of_end(&items),
            StreamFailureKind::RejectedChunk,
            "{name}"
        );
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
        assert_eq!(kind_of_end(&items), kind, "{name}");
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

async fn whole_answer(lane: Lane, base: &str, req: ChatRequest) -> Result<()> {
    let provider: Box<dyn Provider> = match lane {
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
        Lane::Responses => unreachable!("reads a stream"),
    };
    provider.complete(req).await.map(drop)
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

            let answer = whole_answer(lane, &server.uri(), req).await;

            assert!(answer.is_err(), "{lane:?} {name}");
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
        let provider: Box<dyn Provider> = match lane {
            Lane::Invoke => {
                Box::new(bedrock_provider(BedrockApiShape::Invoke, &server.uri()).await)
            }
            Lane::Converse => {
                Box::new(bedrock_provider(BedrockApiShape::Converse, &server.uri()).await)
            }
            _ => Box::new(anthropic_provider(&server.uri())),
        };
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
