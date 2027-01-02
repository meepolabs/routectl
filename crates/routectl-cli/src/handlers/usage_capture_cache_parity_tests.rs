//! A request's cache writes are recorded the same whether its response was
//! complete or streamed. Each row's usage runs through the real Anthropic
//! complete parser and the real stream parser into a capture, and both
//! records must carry the same write total, lifetime split and new input,
//! except where a row states why a streamed split differs.
//! The auto-cache outcome and the per-request cache summary read that total.

use std::collections::BTreeMap;
use std::sync::Arc;

use super::*;
use routectl_providers::anthropic_api::{response, sse::SseState};
use routectl_testkit::{CapturedEvent, capture_events};
use routectl_usage::{UsageCounters, WriterMessage};
use serde_json::json;
use tokio::sync::mpsc;

/// A capture over a channel the test owns, so finalize can queue its row
/// without a writer thread. The receiver keeps the channel open.
fn capture() -> (UsageCapture, mpsc::Receiver<WriterMessage>) {
    let (tx, rx) = mpsc::channel(8);
    let handle = routectl_usage::handle_over_channel_with(tx, Arc::new(UsageCounters::default()));
    let req = routectl_core::ChatRequest {
        model: "m".to_string(),
        ..Default::default()
    };
    let draft = build_usage_draft("anthropic", &req, "req-1".to_string(), Harness::Other);
    let capture = UsageCapture::new(
        draft,
        handle,
        "ingress-1".to_string(),
        RequestObservation::new(),
    );
    (capture, rx)
}

fn complete_body(usage: &str) -> Value {
    let usage: Value = serde_json::from_str(usage).expect("usage json");
    json!({
        "id": "msg_01",
        "type": "message",
        "role": "assistant",
        "model": "claude-opus-4-8",
        "content": [{"type": "text", "text": "ok"}],
        "stop_reason": "end_turn",
        "stop_sequence": null,
        "usage": usage,
    })
}

fn stream_events(opener: &str, delta: &str) -> [String; 2] {
    [
        format!(
            r#"{{"type":"message_start","message":{{"id":"msg_01","type":"message","role":"assistant","content":[],"model":"claude-opus-4-8","stop_reason":null,"stop_sequence":null,"usage":{opener}}}}}"#
        ),
        format!(
            r#"{{"type":"message_delta","delta":{{"stop_reason":"end_turn","stop_sequence":null}},"usage":{delta}}}"#
        ),
    ]
}

fn record_from_complete(usage: &str) -> UsageRecord {
    let (mut capture, _rx) = capture();
    let resp = response::normalize("test", complete_body(usage)).expect("complete parses");
    capture.observe_response(&resp);
    capture.record.clone()
}

fn record_from_stream(opener: &str, delta: &str) -> UsageRecord {
    let (mut capture, _rx) = capture();
    let mut state = SseState::default();
    for event in stream_events(opener, delta) {
        if let Some(chunk) = state.parse_event("test", &event).expect("stream parses") {
            capture.observe_chunk(&chunk);
        }
    }
    capture.record.clone()
}

type Split = Option<&'static [(u32, u64)]>;

/// The lifetime split each path must record.
struct Splits {
    complete: Split,
    stream: Split,
}

const fn same(split: Split) -> Splits {
    Splits {
        complete: split,
        stream: split,
    }
}

/// One request's usage as a complete body and as a stream's opener and
/// closing delta, with the cache-write columns each record must carry.
struct ParityRow {
    name: &'static str,
    complete: &'static str,
    opener: &'static str,
    delta: &'static str,
    total: Option<u64>,
    split: Splits,
}

/// Every way a record's cache-write columns differ from the row, as text.
fn mismatches(row: &ParityRow, path: &str, want: Split, record: &UsageRecord) -> Vec<String> {
    let split = want.map(|pairs| pairs.iter().copied().collect::<BTreeMap<_, _>>());
    let mut out = Vec::new();
    if record.cache_write_tokens != row.total {
        out.push(format!(
            "{} ({path}): total {:?}, want {:?}",
            row.name, record.cache_write_tokens, row.total
        ));
    }
    if record.cache_write_lifetimes != split {
        out.push(format!(
            "{} ({path}): split {:?}, want {split:?}",
            row.name, record.cache_write_lifetimes
        ));
    }
    if record.input_tokens != Some(2) {
        out.push(format!(
            "{} ({path}): input {:?}, want Some(2)",
            row.name, record.input_tokens
        ));
    }
    if record.cache_write_5m.is_some() || record.cache_write_1h.is_some() {
        out.push(format!(
            "{} ({path}): legacy columns {:?} / {:?}, want none",
            row.name, record.cache_write_5m, record.cache_write_1h
        ));
    }
    out
}

/// The total-only closing delta follows the documented Anthropic streaming
/// sample's `message_delta.usage` shape: input, both cache totals and output,
/// no `cache_creation` object
/// (<https://platform.claude.com/docs/en/build-with-claude/streaming>).
const TOTAL_ONLY_2523: &str = r#"{"input_tokens":2,"cache_creation_input_tokens":2523,"cache_read_input_tokens":0,"output_tokens":7}"#;

const PARITY_ROWS: [ParityRow; 9] = [
    ParityRow {
        name: "split",
        complete: r#"{"input_tokens":2,"output_tokens":7,"cache_creation_input_tokens":10,"cache_read_input_tokens":100,"cache_creation":{"ephemeral_5m_input_tokens":4,"ephemeral_1h_input_tokens":6}}"#,
        opener: r#"{"input_tokens":2,"output_tokens":1,"cache_creation_input_tokens":10,"cache_read_input_tokens":100,"cache_creation":{"ephemeral_5m_input_tokens":4,"ephemeral_1h_input_tokens":6}}"#,
        delta: r#"{"input_tokens":2,"output_tokens":7,"cache_creation_input_tokens":10,"cache_read_input_tokens":100,"cache_creation":{"ephemeral_5m_input_tokens":4,"ephemeral_1h_input_tokens":6}}"#,
        total: Some(10),
        split: same(Some(&[(300, 4), (3600, 6)])),
    },
    ParityRow {
        name: "total only",
        complete: r#"{"input_tokens":2,"output_tokens":7,"cache_creation_input_tokens":2523,"cache_read_input_tokens":0}"#,
        opener: r#"{"input_tokens":2,"output_tokens":1,"cache_creation_input_tokens":2523,"cache_read_input_tokens":0}"#,
        delta: TOTAL_ONLY_2523,
        total: Some(2523),
        split: same(None),
    },
    ParityRow {
        name: "observed zero",
        complete: r#"{"input_tokens":2,"output_tokens":7,"cache_creation_input_tokens":0,"cache_read_input_tokens":0,"cache_creation":{"ephemeral_5m_input_tokens":0,"ephemeral_1h_input_tokens":0}}"#,
        opener: r#"{"input_tokens":2,"output_tokens":1,"cache_creation_input_tokens":0,"cache_read_input_tokens":0,"cache_creation":{"ephemeral_5m_input_tokens":0,"ephemeral_1h_input_tokens":0}}"#,
        delta: r#"{"input_tokens":2,"cache_creation_input_tokens":0,"cache_read_input_tokens":0,"output_tokens":7}"#,
        total: Some(0),
        split: same(Some(&[(300, 0), (3600, 0)])),
    },
    ParityRow {
        name: "absent",
        complete: r#"{"input_tokens":2,"output_tokens":7}"#,
        opener: r#"{"input_tokens":2,"output_tokens":1}"#,
        delta: r#"{"output_tokens":7}"#,
        total: None,
        split: same(None),
    },
    ParityRow {
        name: "30m lifetime",
        complete: r#"{"input_tokens":2,"output_tokens":7,"cache_creation_input_tokens":640,"cache_read_input_tokens":0,"cache_creation":{"ephemeral_30m_input_tokens":640}}"#,
        opener: r#"{"input_tokens":2,"output_tokens":1,"cache_creation_input_tokens":640,"cache_read_input_tokens":0,"cache_creation":{"ephemeral_30m_input_tokens":640}}"#,
        delta: r#"{"input_tokens":2,"cache_creation_input_tokens":640,"cache_read_input_tokens":0,"output_tokens":7}"#,
        total: Some(640),
        split: same(Some(&[(1800, 640)])),
    },
    ParityRow {
        name: "refused name keeps the total and leaves the split",
        complete: r#"{"input_tokens":2,"output_tokens":7,"cache_creation_input_tokens":1000,"cache_read_input_tokens":0,"cache_creation":{"ephemeral_5m_input_tokens":600,"ephemeral_input_tokens":400}}"#,
        opener: r#"{"input_tokens":2,"output_tokens":1,"cache_creation_input_tokens":1000,"cache_read_input_tokens":0,"cache_creation":{"ephemeral_5m_input_tokens":600,"ephemeral_input_tokens":400}}"#,
        delta: r#"{"input_tokens":2,"output_tokens":7,"cache_creation_input_tokens":1000,"cache_read_input_tokens":0,"cache_creation":{"ephemeral_5m_input_tokens":600,"ephemeral_input_tokens":400}}"#,
        total: Some(1000),
        split: same(Some(&[(300, 600)])),
    },
    ParityRow {
        name: "opener split with a total-only delta",
        complete: r#"{"input_tokens":2,"output_tokens":7,"cache_creation_input_tokens":2523,"cache_read_input_tokens":0,"cache_creation":{"ephemeral_5m_input_tokens":2523}}"#,
        opener: r#"{"input_tokens":2,"output_tokens":1,"cache_creation_input_tokens":2523,"cache_read_input_tokens":0,"cache_creation":{"ephemeral_5m_input_tokens":2523}}"#,
        delta: TOTAL_ONLY_2523,
        total: Some(2523),
        split: same(Some(&[(300, 2523)])),
    },
    // A server tool writes cache after the opener: the stream keeps the
    // opener's split as a partial split of the larger closing total, while a
    // complete body that states only the total has no split to record.
    ParityRow {
        name: "opener split below the closing total is kept only when streamed",
        complete: r#"{"input_tokens":2,"output_tokens":7,"cache_creation_input_tokens":2523,"cache_read_input_tokens":0}"#,
        opener: r#"{"input_tokens":2,"output_tokens":1,"cache_creation_input_tokens":2000,"cache_read_input_tokens":0,"cache_creation":{"ephemeral_5m_input_tokens":2000}}"#,
        delta: TOTAL_ONLY_2523,
        total: Some(2523),
        split: Splits {
            complete: None,
            stream: Some(&[(300, 2000)]),
        },
    },
    ParityRow {
        name: "opener split above the closing total is dropped",
        complete: r#"{"input_tokens":2,"output_tokens":7,"cache_creation_input_tokens":2523,"cache_read_input_tokens":0}"#,
        opener: r#"{"input_tokens":2,"output_tokens":1,"cache_creation_input_tokens":3000,"cache_read_input_tokens":0,"cache_creation":{"ephemeral_5m_input_tokens":3000}}"#,
        delta: TOTAL_ONLY_2523,
        total: Some(2523),
        split: same(None),
    },
];

#[test]
fn complete_and_streamed_usage_record_the_same_cache_writes() {
    // Arrange / Act
    let failures: Vec<String> = PARITY_ROWS
        .iter()
        .flat_map(|row| {
            let complete = record_from_complete(row.complete);
            let stream = record_from_stream(row.opener, row.delta);
            let mut found = mismatches(row, "complete", row.split.complete, &complete);
            found.extend(mismatches(row, "stream", row.split.stream, &stream));
            found
        })
        .collect();

    // Assert
    assert!(failures.is_empty(), "{failures:#?}");
}

fn outcome_levels(events: &[CapturedEvent]) -> Vec<tracing::Level> {
    events
        .iter()
        .filter(|e| e.message == "cache_auto_outcome")
        .map(|e| e.level)
        .collect()
}

/// Each outcome line's level and the cache read it states.
fn outcomes(events: &[CapturedEvent]) -> Vec<(tracing::Level, Option<String>)> {
    events
        .iter()
        .filter(|e| e.message == "cache_auto_outcome")
        .map(|e| (e.level, e.field("cache_read").map(str::to_owned)))
        .collect()
}

fn summary(events: &[CapturedEvent]) -> Vec<&str> {
    events
        .iter()
        .filter(|e| e.message.starts_with("cache="))
        .map(|e| e.message.as_str())
        .collect()
}

#[test]
fn the_cache_logs_read_the_write_total_of_any_lifetime() {
    // Arrange: an auto-emitted breakpoint that wrote only at a 30m lifetime
    // and read nothing, and a zero write as the control that must stay
    // silent.
    let rows: [(&str, &str, Vec<tracing::Level>, &str); 2] = [
        (
            "30m-only write with no read",
            r#"{"input_tokens":2,"output_tokens":7,"cache_creation_input_tokens":640,"cache_read_input_tokens":0,"cache_creation":{"ephemeral_30m_input_tokens":640}}"#,
            vec![tracing::Level::DEBUG],
            "cache=0/642 (0%)",
        ),
        (
            "zero write",
            r#"{"input_tokens":2,"output_tokens":7,"cache_creation_input_tokens":0,"cache_read_input_tokens":0,"cache_creation":{"ephemeral_5m_input_tokens":0,"ephemeral_1h_input_tokens":0}}"#,
            Vec::new(),
            "cache=0/2 (0%)",
        ),
    ];

    for (name, usage, want_outcome, want_summary) in rows {
        // Act
        let (_, events) = finalized(AUTO_EMITTED, usage, None);

        // Assert
        assert_eq!(outcome_levels(&events), want_outcome, "{name}: {events:#?}");
        assert_eq!(summary(&events), vec![want_summary], "{name}");
    }
}

/// One stream usage chunk, as the capture receives it.
fn usage_chunk(usage: routectl_core::schema::UsageDelta) -> routectl_core::ChatChunk {
    routectl_core::ChatChunk {
        usage: Some(usage),
        ..Default::default()
    }
}

fn split_5m(tokens: u32) -> Option<routectl_core::schema::CacheCreation> {
    Some(routectl_core::schema::CacheCreation::from_lifetimes([(
        300, tokens,
    )]))
}

fn input_after(chunks: Vec<routectl_core::schema::UsageDelta>) -> Option<u64> {
    let (mut capture, _rx) = capture();
    for usage in chunks {
        capture.observe_chunk(&usage_chunk(usage));
    }
    capture.record.input_tokens
}

#[test]
fn streamed_input_subtracts_the_latest_cache_totals_from_the_latest_prompt() {
    use routectl_core::schema::UsageDelta;
    // Arrange: prompt, cache read and write total arriving in different
    // chunks and orders; each row's input is prompt - latest read - latest
    // effective write total.
    let rows: [(&str, Vec<UsageDelta>, Option<u64>); 6] = [
        (
            "split with the prompt, then a mismatching total alone",
            vec![
                UsageDelta {
                    prompt_tokens: Some(1000),
                    cache_read_input_tokens: Some(600),
                    cache_creation: split_5m(300),
                    ..Default::default()
                },
                UsageDelta {
                    cache_creation_input_tokens: Some(200),
                    ..Default::default()
                },
            ],
            Some(200),
        ),
        (
            "cache read only in a later chunk",
            vec![
                UsageDelta {
                    prompt_tokens: Some(1000),
                    ..Default::default()
                },
                UsageDelta {
                    cache_read_input_tokens: Some(600),
                    ..Default::default()
                },
            ],
            Some(400),
        ),
        (
            "prompt in a later chunk than the write",
            vec![
                UsageDelta {
                    cache_creation_input_tokens: Some(300),
                    ..Default::default()
                },
                UsageDelta {
                    prompt_tokens: Some(1000),
                    ..Default::default()
                },
            ],
            Some(700),
        ),
        (
            "fully cached prompt",
            vec![UsageDelta {
                prompt_tokens: Some(900),
                cache_read_input_tokens: Some(600),
                cache_creation_input_tokens: Some(300),
                ..Default::default()
            }],
            Some(0),
        ),
        (
            "no prompt seen",
            vec![UsageDelta {
                cache_read_input_tokens: Some(600),
                cache_creation_input_tokens: Some(300),
                completion_tokens: Some(7),
                ..Default::default()
            }],
            None,
        ),
        ("no usage chunk at all", Vec::new(), None),
    ];

    for (name, chunks, want) in rows {
        // Act
        let input = input_after(chunks);

        // Assert
        assert_eq!(input, want, "{name}");
    }
}

#[test]
fn anthropic_stream_order_records_the_closing_delta_input() {
    // Arrange: the real opener-then-closing-delta order through the stream
    // parser, every cache field on the closing delta (prompt 1000 =
    // 100 new + 600 read + 300 written).
    let opener = r#"{"input_tokens":100,"output_tokens":1,"cache_creation_input_tokens":300,"cache_read_input_tokens":600}"#;
    let delta = r#"{"input_tokens":100,"output_tokens":7,"cache_creation_input_tokens":300,"cache_read_input_tokens":600,"cache_creation":{"ephemeral_5m_input_tokens":300}}"#;

    // Act
    let record = record_from_stream(opener, delta);

    // Assert
    assert_eq!(record.input_tokens, Some(100));
    assert_eq!(record.cache_read, Some(600));
    assert_eq!(record.cache_write_tokens, Some(300));
}

/// The record's cache read, then the finalize-time log lines, of one request
/// under `strategy`: a complete body stating `usage`, or a stream opening with
/// `usage` and closing with `delta`.
fn finalized(
    strategy: &'static str,
    usage: &str,
    delta: Option<&str>,
) -> (Option<u64>, Vec<CapturedEvent>) {
    let mut recorded = None;
    let events = capture_events(|| {
        let (mut capture, _rx) = capture();
        capture.cache_strategy = Some(strategy);
        if let Some(delta) = delta {
            let mut state = SseState::default();
            for event in stream_events(usage, delta) {
                if let Some(chunk) = state.parse_event("test", &event).expect("stream parses") {
                    capture.observe_chunk(&chunk);
                }
            }
        } else {
            let resp = response::normalize("test", complete_body(usage)).expect("complete parses");
            capture.observe_response(&resp);
        }
        recorded = capture.record.cache_read;
        capture.finalize(Outcome::Ok);
    });
    (recorded, events)
}

#[test]
fn one_cache_outcome_is_debug_with_its_read_and_silent_without_a_report() {
    use routectl_core::cache_decision::CALLER_SUPPLIED;
    use tracing::Level;
    // Arrange: every request writes 300 tokens beside 100 uncached ones.
    // (case, strategy, complete usage or stream opener, closing delta when
    // streamed, recorded read, outcome level, breadcrumb, read on the
    // finished line). An outcome line also states the recorded read, which
    // is what tells an unread write from a healthy one.
    const MISSING: &str =
        r#"{"input_tokens":100,"output_tokens":7,"cache_creation_input_tokens":300}"#;
    const ZERO: &str = r#"{"input_tokens":100,"output_tokens":7,"cache_creation_input_tokens":300,"cache_read_input_tokens":0}"#;
    const HIT: &str = r#"{"input_tokens":100,"output_tokens":7,"cache_creation_input_tokens":300,"cache_read_input_tokens":600}"#;
    const OUTPUT_ONLY: Option<&str> = Some(r#"{"output_tokens":7}"#);
    const NO_READ: &str = "cache=0/400 (0%)";
    const READ: &str = "cache=600/1000 (60%)";
    const SKIPPED: &str = "auto_skipped:no_capability";
    type Row = (
        &'static str,
        &'static str,
        &'static str,
        Option<&'static str>,
        Option<u64>,
        Option<Level>,
        &'static str,
        &'static str,
    );
    #[rustfmt::skip]
    let rows: [Row; 11] = [
        ("complete, missing", AUTO_EMITTED, MISSING, None, None, None, NO_READ, "-"),
        ("complete, zero", AUTO_EMITTED, ZERO, None, Some(0), Some(Level::DEBUG), NO_READ, "0"),
        ("complete, hit", AUTO_EMITTED, HIT, None, Some(600), Some(Level::DEBUG), READ, "600"),
        ("stream, missing", AUTO_EMITTED, MISSING, OUTPUT_ONLY, None, None, NO_READ, "-"),
        ("stream, zero opener", AUTO_EMITTED, ZERO, OUTPUT_ONLY, Some(0), Some(Level::DEBUG), NO_READ, "0"),
        ("stream, restated zero", AUTO_EMITTED, ZERO, Some(ZERO), Some(0), Some(Level::DEBUG), NO_READ, "0"),
        ("stream, hit", AUTO_EMITTED, HIT, OUTPUT_ONLY, Some(600), Some(Level::DEBUG), READ, "600"),
        ("caller's marker, zero", CALLER_SUPPLIED, ZERO, None, Some(0), None, NO_READ, "0"),
        ("caller's marker, stream zero", CALLER_SUPPLIED, ZERO, OUTPUT_ONLY, Some(0), None, NO_READ, "0"),
        ("skipped marker, zero", SKIPPED, ZERO, None, Some(0), None, NO_READ, "0"),
        ("skipped marker, stream zero", SKIPPED, ZERO, OUTPUT_ONLY, Some(0), None, NO_READ, "0"),
    ];

    // Act: every row runs, so one failure does not hide another.
    let failures: Vec<String> = rows
        .into_iter()
        .filter_map(
            |(name, strategy, usage, delta, read, level, breadcrumb, finished)| {
                let (recorded, events) = finalized(strategy, usage, delta);
                let finished_read = events
                    .iter()
                    .find(|e| e.message == "request finished")
                    .and_then(|e| e.field("cache_read"));
                let got = (recorded, outcomes(&events), summary(&events), finished_read);
                let want = (
                    read,
                    level
                        .map(|l| (l, read.map(|n| n.to_string())))
                        .into_iter()
                        .collect(),
                    vec![breadcrumb],
                    Some(finished),
                );
                (got != want).then(|| format!("{name}: got {got:?}, want {want:?}"))
            },
        )
        .collect();

    // Assert
    assert!(failures.is_empty(), "{failures:#?}");
}

/// The outcome levels of requests finalized in turn over one shared count,
/// each writing 300 tokens with the read it states, its strategy the decision
/// for both markers.
fn outcome_levels_over_one_count(requests: &[(&'static str, u64)]) -> Vec<tracing::Level> {
    let unread_writes = Arc::<UnreadCacheWrites>::default();
    let events = capture_events(|| {
        for (strategy, read) in requests {
            let (mut capture, _rx) = capture();
            capture.unread_writes = Arc::clone(&unread_writes);
            capture.cache_strategy = Some(strategy);
            capture.record.cache_front_decision = Some((*strategy).to_string());
            capture.record.cache_write_tokens = Some(300);
            capture.record.cache_read = Some(*read);
            capture.finalize(Outcome::Ok);
        }
    });
    outcome_levels(&events)
}

#[test]
fn reads_between_unread_writes_do_not_hold_back_the_warning() {
    use tracing::Level;
    // Arrange: every unread write is followed by a write that was read.
    let requests = [(AUTO_EMITTED, 0), (AUTO_EMITTED, 600)].repeat(20);

    // Act
    let levels = outcome_levels_over_one_count(&requests);

    // Assert: forty DEBUG lines, and the warning right after the 20th unread
    // write's own.
    let mut want = vec![Level::DEBUG; 41];
    want[39] = Level::WARN;
    assert_eq!(levels, want);
}

#[test]
fn unread_writes_under_any_other_strategy_are_neither_logged_nor_counted() {
    use tracing::Level;
    // Arrange: twenty unread writes under every other decision, then nineteen
    // of routectl's own, one short of the threshold.
    let mut requests: Vec<(&str, u64)> = routectl_core::cache_decision::CACHE_DECISION_TOKENS
        .iter()
        .filter(|token| **token != AUTO_EMITTED)
        .flat_map(|token| [(*token, 0); 20])
        .collect();
    assert_eq!(requests.len(), 180, "nine other decisions");
    requests.extend([(AUTO_EMITTED, 0); 19]);

    // Act
    let levels = outcome_levels_over_one_count(&requests);

    // Assert
    assert_eq!(levels, [Level::DEBUG; 19]);
}
