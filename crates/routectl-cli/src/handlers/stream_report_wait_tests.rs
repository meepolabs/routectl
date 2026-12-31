//! A listed stream whose client stops reading: its request is outlined and its
//! body dropped after a limit, and the client can still read every byte. The
//! clock is paused, and the response body is polled by hand where a connection
//! would poll it.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use futures::stream::BoxStream;
use http_body_util::BodyExt as _;
use routectl_core::wire_check::{IngressDialect, IngressWire};
use routectl_core::{ChatChunk, ChatRequest, Error, Result};
use routectl_usage::test_support::start_writer;
use routectl_usage::{CHANNEL_CAPACITY, UsageRecord};
use serde_json::json;

use super::{
    REPORT_WAIT_LIMIT, StreamRequestContext, StreamTurn, build_sse_response,
    render_checked_stream_task,
};
use crate::handlers::usage_capture::UsageCapture;
use crate::ingress::SseEvent;
use crate::ingress::openai::OpenAiIngress;
use crate::server::problems::ProblemStore;

/// As many events as the channel to the client holds.
const CHANNEL: usize = 64;

/// How the provider ends the stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum End {
    Healthy,
    Broken,
}

struct Turn {
    body: axum::body::Body,
    store: Arc<ProblemStore>,
    /// The client's body, held here too.
    request: Bytes,
}

/// Render `chunks` chunks and then `end` to a client, for a request that is
/// listed for a loss.
fn turn(chunks: usize, end: End) -> Turn {
    let chunk = |n: usize| -> Result<ChatChunk> {
        let text = format!("text {n}");
        let chunk = json!({"id": "c", "model": "m",
            "choices": [{"index": 0, "delta": {"content": text}}]});
        Ok(serde_json::from_value(chunk).expect("a chunk"))
    };
    let mut items: Vec<Result<ChatChunk>> = (0..chunks).map(chunk).collect();
    if end == End::Broken {
        items.push(Err(Error::Streaming("synthetic".into())));
    }
    let upstream: BoxStream<'static, Result<ChatChunk>> = Box::pin(futures::stream::iter(items));

    let request = Bytes::from(br#"{"messages":[]}"#.to_vec());
    drop(request.clone());
    let mut req = ChatRequest::default();
    req.routectl_internal.ingress_wire = Some(IngressWire {
        bytes: request.clone(),
        dialect: IngressDialect::Chat,
        client_version: None,
    });
    let dir = crate::test_usage_dir::usage_dir();
    let (usage, _writer) = start_writer(dir.join("usage.db"), CHANNEL_CAPACITY, 0);
    let store = Arc::<ProblemStore>::default();
    let capture = UsageCapture::for_request(
        UsageRecord::default(),
        usage,
        "openai".into(),
        &mut req,
        Arc::default(),
        Arc::clone(&store),
    );
    let slot = req.routectl_internal.observation.take().expect("a slot");
    slot.note_translation_drop("lane", "class");
    drop(req);

    let (tx, rx) = tokio::sync::mpsc::channel::<SseEvent>(CHANNEL);
    let config = Arc::new(routectl_router::Config::default());
    tokio::spawn(render_checked_stream_task(
        upstream,
        OpenAiIngress,
        capture,
        tx,
        Arc::new(routectl_router::Router::new(config)),
        StreamTurn::unmetered(None, StreamRequestContext::default()),
        None,
    ));
    Turn {
        body: build_sse_response(rx, "openai").into_body(),
        store,
        request,
    }
}

/// The next `frames` frames of `turn`, or all that are left. A connection lets
/// go of a body once it has ended, and so does this.
async fn read(turn: &mut Turn, frames: usize) -> Vec<u8> {
    let mut read = Vec::new();
    for _ in 0..frames {
        let Some(frame) = turn.body.frame().await else {
            turn.body = axum::body::Body::empty();
            break;
        };
        read.extend(frame.expect("a frame").into_data().expect("data"));
    }
    read
}

/// The second the first event of `stream` says it was made in.
fn created(stream: &str) -> &str {
    let (_, rest) = stream.split_once("\"created\":").expect("a stamp");
    rest.split_once(',').expect("more members").0
}

/// `stream` stamped as made when `other` was. An event whose stamp differs
/// from that of its stream's first event keeps it.
fn made_with(stream: &[u8], other: &[u8]) -> String {
    let stream = String::from_utf8_lossy(stream);
    let other = String::from_utf8_lossy(other);
    let stamp = |second: &str| format!("\"created\":{second},");
    stream.replace(&stamp(created(&stream)), &stamp(created(&other)))
}

#[tokio::test(start_paused = true)]
async fn a_client_that_stops_reading_holds_the_body_no_longer_than_the_limit() {
    let rows = [
        // Every event waits in the channel, and the last ones have no room.
        ("no room for the end marker", CHANNEL - 1, End::Healthy, 0),
        ("no room for the error events", CHANNEL, End::Broken, 0),
        // The connection took every event and does not come back.
        ("all taken", 3, End::Healthy, 4),
    ];
    for (name, chunks, end, taken) in rows {
        let mut prompt = turn(chunks, end);
        let whole = read(&mut prompt, usize::MAX).await;
        assert!(!whole.is_empty(), "{name}");
        tokio::time::sleep(Duration::from_millis(1)).await;
        assert_eq!(
            prompt.store.snapshot().rows.len(),
            1,
            "{name}: a client that reads"
        );

        let mut stalled = turn(chunks, end);
        let mut got = read(&mut stalled, taken).await;
        let almost = REPORT_WAIT_LIMIT.saturating_sub(Duration::from_millis(1));
        tokio::time::sleep(almost).await;
        assert_eq!(
            stalled.store.snapshot().rows.len(),
            0,
            "{name}: before the limit"
        );
        assert!(!stalled.request.is_unique(), "{name}: the body is held");
        tokio::time::sleep(Duration::from_millis(2)).await;

        let rows = stalled.store.snapshot().rows;
        assert_eq!(rows.len(), 1, "{name}: after the limit");
        assert!(rows[0].outline.is_some(), "{name}");
        assert!(stalled.request.is_unique(), "{name}: the body is let go");
        got.extend(read(&mut stalled, usize::MAX).await);
        assert_eq!(
            made_with(&got, &whole),
            String::from_utf8_lossy(&whole),
            "{name}: a client that reads later"
        );
        assert_eq!(
            stalled.store.snapshot().rows[0].count,
            1,
            "{name}: listed once"
        );
    }
}
