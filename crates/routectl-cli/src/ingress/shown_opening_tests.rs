//! A shown opening on the Anthropic early frame: what the frame renders, and
//! which response edits the frame declares once the dispatch has settled
//! whether the shown attempt served.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;

use axum::http::HeaderMap;
use routectl_core::wire_check::{EditKind, EditSite};
use routectl_core::{CacheCreation, OpeningUsage, OpeningUsageOrigin};
use routectl_router::{
    AliasValue, AttemptOpening, Config, ModelEntry, ProviderEntry, RetryPolicy, RouterOptions,
};
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::ShownOpening;
use crate::ingress::anthropic::AnthropicIngress;
use crate::ingress::{IngressAdapter, ResponseEdits, StreamRequestContext};

const ESTIMATE: u64 = 4_321;
const INPUT: u32 = 13;
const CACHE_WRITE: u32 = 317;
const CACHE_READ: u32 = 41_000;
const WRITE_5M: u32 = 300;
const WRITE_1H: u32 = 17;
const FAILED_INPUT: u32 = 555;
const WINNER_INPUT: u32 = 21;

fn cache_bearing_opening() -> OpeningUsage {
    let mut opening =
        OpeningUsage::new(OpeningUsageOrigin::AnthropicMessages, Instant::now(), INPUT);
    opening.cache_creation_input_tokens = Some(CACHE_WRITE);
    opening.cache_read_input_tokens = Some(CACHE_READ);
    opening.cache_creation = Some(CacheCreation::from_lifetimes([
        (300, WRITE_5M),
        (3_600, WRITE_1H),
    ]));
    opening
}

fn input_only_opening() -> OpeningUsage {
    OpeningUsage::new(OpeningUsageOrigin::AnthropicMessages, Instant::now(), INPUT)
}

fn context(early_opening: Option<ShownOpening>) -> StreamRequestContext {
    StreamRequestContext {
        input_tokens_estimate: ESTIMATE,
        model: "m".into(),
        early_opening,
        ..StreamRequestContext::default()
    }
}

/// The usage object of the early frame's `message_start`.
fn early_frame_usage(ctx: &StreamRequestContext) -> Value {
    let mut state = AnthropicIngress.new_stream_state(ctx);
    let events = AnthropicIngress.early_frame(state.as_mut());
    assert_eq!(events.len(), 1, "the early frame is one message_start");
    let start: Value = serde_json::from_str(&events[0].data).expect("JSON");
    start["message"]["usage"].clone()
}

/// The `(path, kind)` of every `/usage` edit the early frame declares once
/// the response check is installed.
fn declared_usage_edits(ctx: &StreamRequestContext) -> Vec<(String, EditKind)> {
    let mut state = AnthropicIngress.new_stream_state(ctx);
    let _ = AnthropicIngress.early_frame(state.as_mut());
    let mut edits = ResponseEdits::recording();
    AnthropicIngress.declare_early_frame_edits(state.as_mut(), &mut edits);
    edits
        .as_slice()
        .iter()
        .filter(|e| e.path().starts_with("/usage"))
        .inspect(|e| assert_eq!(e.site(), EditSite::StreamEnvelopeStamp))
        .map(|e| (e.path().to_owned(), e.kind()))
        .collect()
}

fn adds(paths: &[&str]) -> Vec<(String, EditKind)> {
    paths
        .iter()
        .map(|path| ((*path).to_owned(), EditKind::Add))
        .collect()
}

#[test]
fn early_frame_renders_a_shown_opening_field_for_field() {
    // Arrange
    let shown = ShownOpening::new(cache_bearing_opening(), 1, AttemptOpening::new());

    // Act
    let usage = early_frame_usage(&context(Some(shown)));

    // Assert
    assert_eq!(
        usage,
        json!({
            "input_tokens": INPUT,
            "output_tokens": 0,
            "cache_creation_input_tokens": CACHE_WRITE,
            "cache_read_input_tokens": CACHE_READ,
            "cache_creation": {
                "ephemeral_5m_input_tokens": WRITE_5M,
                "ephemeral_1h_input_tokens": WRITE_1H,
            },
        })
    );
}

#[test]
fn early_frame_without_a_shown_opening_renders_the_estimate() {
    // Act
    let usage = early_frame_usage(&context(None));

    // Assert
    assert_eq!(usage, json!({"input_tokens": ESTIMATE, "output_tokens": 0}));
}

#[test]
fn an_opening_whose_attempt_has_not_served_is_declared_at_each_path_it_rendered() {
    let rows: [(&str, Option<OpeningUsage>, &[&str]); 3] = [
        ("no shown opening: today's estimate", None, &["/usage"]),
        (
            "input-only opening",
            Some(input_only_opening()),
            &["/usage"],
        ),
        (
            "cache-bearing opening",
            Some(cache_bearing_opening()),
            &[
                "/usage",
                "/usage/cache_creation_input_tokens",
                "/usage/cache_read_input_tokens",
                "/usage/cache_creation",
                "/usage/cache_creation/ephemeral_5m_input_tokens",
                "/usage/cache_creation/ephemeral_1h_input_tokens",
            ],
        ),
    ];
    for (row, opening, expected) in rows {
        // Arrange: a fresh slot, so attempt 1 has not served.
        let shown = opening.map(|usage| ShownOpening::new(usage, 1, AttemptOpening::new()));

        // Act
        let mut declared = declared_usage_edits(&context(shown));

        // Assert
        declared.sort_by(|a, b| a.0.cmp(&b.0));
        let mut expected = adds(expected);
        expected.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(declared, expected, "{row}");
    }
}

#[test]
fn an_empty_slot_has_no_snapshot() {
    assert!(ShownOpening::snapshot(&AttemptOpening::new()).is_none());
}

fn message_start(id: &str, input: u32) -> String {
    format!(
        "event: message_start\ndata: {}\n\n",
        json!({"type": "message_start", "message": {
            "id": id, "type": "message", "role": "assistant", "content": [],
            "model": "upstream", "stop_reason": null, "stop_sequence": null,
            "usage": {"input_tokens": input, "output_tokens": 0,
                      "cache_creation_input_tokens": CACHE_WRITE,
                      "cache_read_input_tokens": CACHE_READ}}})
    )
}

const TEXT_EVENTS: &str = concat!(
    "event: content_block_start\n",
    "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
    "event: content_block_delta\n",
    "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"ok\"}}\n\n",
    "event: content_block_stop\n",
    "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
    "event: message_delta\n",
    "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":1}}\n\n",
    "event: message_stop\n",
    "data: {\"type\":\"message_stop\"}\n\n",
);

const OVERLOADED_EVENT: &str = "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"overloaded\"}}\n\n";

async fn sse_upstream(body: String) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(body),
        )
        .mount(&server)
        .await;
    server
}

/// Stream one request through a real router whose alias walks `legs` in
/// order, with a slot installed, to the end of the served stream.
async fn stream_through(legs: &[&MockServer]) -> AttemptOpening {
    let providers = legs
        .iter()
        .enumerate()
        .map(|(i, leg)| {
            let entry = ProviderEntry::anthropic_api(crate::test_secret::file_ref("k"))
                .with_base_url(leg.uri());
            (format!("p{i}"), entry)
        })
        .collect::<BTreeMap<_, _>>();
    let models = (0..legs.len())
        .map(|i| {
            (
                format!("m{i}"),
                ModelEntry::new(format!("p{i}"), "upstream"),
            )
        })
        .collect::<BTreeMap<_, _>>();
    let chain = (0..legs.len()).map(|i| format!("m{i}")).collect();
    let mut retry = RetryPolicy::default();
    retry.max_attempts = 1;
    let config = Config {
        providers,
        models,
        aliases: BTreeMap::from([("a".to_string(), AliasValue::Chain(chain))]),
        retry,
        ..Default::default()
    };
    let secrets: Arc<dyn routectl_auth::SecretStore> = Arc::new(routectl_auth::MemoryStore::new());
    let router = crate::server::build_router_from_config(Arc::new(config), secrets)
        .await
        .expect("build router");
    let body = json!({
        "model": "a", "max_tokens": 16, "stream": true,
        "messages": [{"role": "user", "content": "hi"}]
    });
    let req = AnthropicIngress
        .parse_request(&HeaderMap::new(), &serde_json::to_vec(&body).expect("json"))
        .expect("parse");
    let slot = AttemptOpening::new();
    let mut opts = RouterOptions::new();
    opts.attempt_opening = Some(slot.clone());
    let upstream = router
        .stream_with_options(req, opts)
        .await
        .result
        .expect("a leg commits");
    let _ = futures::StreamExt::collect::<Vec<_>>(upstream).await;
    slot
}

#[tokio::test]
async fn an_opening_whose_attempt_served_declares_no_usage_edit() {
    // Arrange: one leg opens and serves; the shown opening is its own.
    let leg = sse_upstream(format!("{}{TEXT_EVENTS}", message_start("msg_1", INPUT))).await;
    let slot = stream_through(&[&leg]).await;
    let shown = ShownOpening::snapshot(&slot).expect("the serving attempt's opening");
    assert_eq!(shown.usage().input_tokens, INPUT, "positive control");
    assert!(shown.served(), "positive control: attempt 1 committed");

    // Act
    let declared = declared_usage_edits(&context(Some(shown)));

    // Assert
    assert_eq!(declared, Vec::new());
}

#[tokio::test]
async fn an_opening_from_an_attempt_that_lost_to_a_later_one_is_declared() {
    // Arrange: attempt 1 opens then fails before content; attempt 2 serves.
    let lost = sse_upstream(format!(
        "{}{OVERLOADED_EVENT}",
        message_start("msg_lost", FAILED_INPUT)
    ))
    .await;
    let winner = sse_upstream(format!(
        "{}{TEXT_EVENTS}",
        message_start("msg_win", WINNER_INPUT)
    ))
    .await;
    let slot = stream_through(&[&lost, &winner]).await;
    assert_eq!(
        slot.served(),
        Some(2),
        "positive control: the second leg served"
    );
    let mut failed = input_only_opening();
    failed.input_tokens = FAILED_INPUT;
    let shown = ShownOpening::new(failed, 1, slot);

    // Act
    let declared = declared_usage_edits(&context(Some(shown)));

    // Assert
    assert_eq!(declared, adds(&["/usage"]));
}

/// The `/usage` findings of the response check's diff between the serving
/// upstream's stream and the client's stream (early frame first), under
/// `edits`.
fn usage_findings(
    upstream_sse: &str,
    client: &[crate::ingress::SseEvent],
    edits: &[routectl_core::wire_check::DeclaredEdit],
) -> Vec<String> {
    use routectl_core::wire_check::{
        Assembled, IngressDialect, LaneClass, SseFrame, StreamAssembler, StreamExit, diff,
    };
    let assemble = |frames: Vec<(Option<String>, String)>| {
        let mut assembler = StreamAssembler::new(IngressDialect::Anthropic);
        for (event, data) in &frames {
            assembler.push(SseFrame::new(event.as_deref(), data));
        }
        match assembler.finish(StreamExit::Ended) {
            Assembled::Complete(body) => body,
            Assembled::Incomplete(reason) => panic!("incomplete: {reason:?}"),
        }
    };
    let upstream = assemble(sse_blocks(upstream_sse));
    let client = assemble(
        client
            .iter()
            .map(|e| (e.event.clone(), e.data.clone()))
            .collect(),
    );
    diff(&upstream, &client, LaneClass::Fidelity, edits)
        .findings
        .iter()
        .map(|f| f.path.as_str().to_owned())
        .filter(|path| path.starts_with("/usage"))
        .collect()
}

fn sse_blocks(raw: &str) -> Vec<(Option<String>, String)> {
    raw.split("\n\n")
        .filter(|block| !block.trim().is_empty())
        .map(|block| {
            let event = block
                .lines()
                .find_map(|l| l.strip_prefix("event: "))
                .map(str::to_owned);
            let data = block
                .lines()
                .find_map(|l| l.strip_prefix("data: "))
                .unwrap_or_default()
                .to_owned();
            (event, data)
        })
        .collect()
}

#[test]
fn the_declared_cache_paths_explain_a_lost_attempts_cache_counts_to_the_response_check() {
    // Arrange: a cache-bearing opening from an attempt that did not serve
    // went out first; the serving upstream reports no cache counts.
    let serving = format!(
        "event: message_start\ndata: {}\n\n{TEXT_EVENTS}",
        json!({"type": "message_start", "message": {
            "id": "msg_win", "type": "message", "role": "assistant", "content": [],
            "model": "upstream", "stop_reason": null, "stop_sequence": null,
            "usage": {"input_tokens": WINNER_INPUT, "output_tokens": 0}}})
    );
    let shown = ShownOpening::new(cache_bearing_opening(), 1, AttemptOpening::new());
    let ctx = context(Some(shown));
    let mut state = AnthropicIngress.new_stream_state(&ctx);
    let mut client = AnthropicIngress.early_frame(state.as_mut());
    let mut edits = ResponseEdits::recording();
    AnthropicIngress.declare_early_frame_edits(state.as_mut(), &mut edits);
    let mut parser = routectl_providers::anthropic_api::sse::SseState::default();
    for (_, data) in sse_blocks(&serving) {
        if let Some(chunk) = parser.parse_event("p", &data).expect("parses") {
            client.extend(
                AnthropicIngress
                    .render_chunk_declared(chunk, state.as_mut(), &mut edits)
                    .expect("renders"),
            );
        }
    }
    client.extend(AnthropicIngress.render_eos_declared(state.as_mut(), &mut edits));
    let without_cache_paths: Vec<_> = edits
        .as_slice()
        .iter()
        .filter(|e| !e.path().starts_with("/usage/cache"))
        .cloned()
        .collect();

    // Act
    let declared = usage_findings(&serving, &client, edits.as_slice());
    let undeclared = usage_findings(&serving, &client, &without_cache_paths);

    // Assert
    assert_eq!(declared, Vec::<String>::new());
    assert!(
        undeclared
            .iter()
            .any(|path| path.starts_with("/usage/cache")),
        "positive control: the cache counts differ from the serving upstream's: {undeclared:?}"
    );
}
