//! The openai-compat response normalization declares, on a tap that checks
//! the response, exactly the edits it makes: the `reasoning_content` rename
//! and lift, and `reasoning_tokens`, `cache_read_input_tokens` and
//! `cache_creation_input_tokens` lifted from a usage sub-bag. A tap that does not check the response
//! records nothing. The cache-write lift itself gives the same total on the
//! complete and the streaming path.

use routectl_core::wire_check::{EditKind, EditSite, IngressDialect, Leg, WireTap};
use serde_json::{Value, json};

use super::declare_response_lifts;
use crate::openai_compat::ReasoningDialect;

fn declared(tap: &WireTap) -> Vec<(EditSite, String, EditKind)> {
    tap.take_response()
        .edits(Leg::Response)
        .iter()
        .map(|e| (e.site(), e.path().to_string(), e.kind()))
        .collect()
}

fn body(message: Value, usage: Value) -> Value {
    json!({"choices": [{"index": 0, "message": message}], "usage": usage})
}

fn chunk(delta: Value) -> Value {
    json!({"choices": [{"index": 0, "delta": delta}]})
}

/// One row: its name, the upstream body or chunk, the dialect, whether it
/// streamed, and the edits expected.
type LiftRow = (
    &'static str,
    Value,
    ReasoningDialect,
    bool,
    Vec<(EditSite, &'static str, EditKind)>,
);

#[test]
fn each_response_lift_is_declared_only_when_it_fires() {
    use EditKind::{Add, Remove};
    use EditSite::{CachedTokensAdd, ReasoningContentLift, UsageCountLift};

    let reasoning = json!({"role": "assistant", "content": "x", "reasoning_content": "why"});
    let plain = json!({"role": "assistant", "content": "x"});
    let no_usage = json!({"prompt_tokens": 1});
    let rc = "/choices/*/message/reasoning_content";
    let details = "/choices/*/message/reasoning_details";
    let r = "/choices/*/message/reasoning";
    let cache = "/usage/cache_read_input_tokens";
    let write = "/usage/cache_creation_input_tokens";
    let reasoning_count = "/usage/reasoning_tokens";
    let rows: [LiftRow; 15] = [
        (
            "lifting dialect, complete body",
            body(reasoning.clone(), no_usage.clone()),
            ReasoningDialect::DeepSeek,
            false,
            vec![
                (ReasoningContentLift, rc, Remove),
                (ReasoningContentLift, details, Add),
            ],
        ),
        (
            "lifting dialect, stream chunk",
            chunk(json!({"reasoning_content": "why"})),
            ReasoningDialect::DeepSeek,
            true,
            vec![
                (ReasoningContentLift, rc, Remove),
                (ReasoningContentLift, details, Add),
                (ReasoningContentLift, r, Add),
            ],
        ),
        (
            "lifting dialect, complete body under reasoning",
            body(
                json!({"role": "assistant", "content": "x", "reasoning": "why"}),
                no_usage.clone(),
            ),
            ReasoningDialect::DeepSeek,
            false,
            vec![
                (ReasoningContentLift, details, Add),
                (ReasoningContentLift, r, Remove),
            ],
        ),
        (
            "lifting dialect, stream chunk under reasoning",
            chunk(json!({"reasoning": "why"})),
            ReasoningDialect::DeepSeek,
            true,
            vec![(ReasoningContentLift, details, Add)],
        ),
        (
            "lifting dialect, empty reasoning_content renames without a lift",
            chunk(json!({"reasoning_content": ""})),
            ReasoningDialect::DeepSeek,
            true,
            vec![
                (ReasoningContentLift, rc, Remove),
                (ReasoningContentLift, r, Add),
            ],
        ),
        (
            "non-lifting dialect renames only",
            body(reasoning.clone(), no_usage.clone()),
            ReasoningDialect::OpenAi,
            false,
            vec![
                (ReasoningContentLift, rc, Remove),
                (ReasoningContentLift, r, Add),
            ],
        ),
        (
            "reasoning already set keeps it",
            body(
                json!({"role": "assistant", "reasoning": "a", "reasoning_content": "b"}),
                no_usage.clone(),
            ),
            ReasoningDialect::OpenAi,
            false,
            vec![],
        ),
        (
            "cached tokens lifted from the OpenAI sub-bag",
            body(
                plain.clone(),
                json!({"prompt_tokens_details": {"cached_tokens": 4}}),
            ),
            ReasoningDialect::OpenAi,
            false,
            vec![(CachedTokensAdd, cache, Add)],
        ),
        (
            "cached tokens already top-level",
            body(
                plain.clone(),
                json!({"cache_read_input_tokens": 4,
                       "prompt_tokens_details": {"cached_tokens": 4}}),
            ),
            ReasoningDialect::OpenAi,
            false,
            vec![],
        ),
        (
            "cache write lifted from the OpenAI sub-bag",
            body(
                plain.clone(),
                json!({"prompt_tokens_details": {"cache_write_tokens": 4}}),
            ),
            ReasoningDialect::OpenAi,
            false,
            vec![(CachedTokensAdd, write, Add)],
        ),
        (
            "cache write already top-level",
            body(
                plain.clone(),
                json!({"cache_creation_input_tokens": 4,
                       "prompt_tokens_details": {"cache_write_tokens": 4}}),
            ),
            ReasoningDialect::OpenAi,
            false,
            vec![],
        ),
        (
            "reasoning tokens lifted from the completion sub-bag",
            body(
                plain.clone(),
                json!({"completion_tokens_details": {"reasoning_tokens": 7}}),
            ),
            ReasoningDialect::OpenAi,
            false,
            vec![(UsageCountLift, reasoning_count, Add)],
        ),
        (
            "reasoning tokens lifted on a stream's usage chunk",
            json!({"choices": [],
                   "usage": {"completion_tokens_details": {"reasoning_tokens": 7}}}),
            ReasoningDialect::OpenAi,
            true,
            vec![(UsageCountLift, reasoning_count, Add)],
        ),
        (
            "reasoning tokens already top-level",
            body(
                plain.clone(),
                json!({"reasoning_tokens": 7,
                       "completion_tokens_details": {"reasoning_tokens": 7}}),
            ),
            ReasoningDialect::OpenAi,
            false,
            vec![],
        ),
        (
            "nothing to lift",
            body(plain, no_usage),
            ReasoningDialect::DeepSeek,
            false,
            vec![],
        ),
    ];

    for (name, raw, dialect, streamed, want) in rows {
        let tap = WireTap::checking_response(IngressDialect::Chat);
        declare_response_lifts(Some(&tap), &raw, dialect, streamed);
        let want: Vec<(EditSite, String, EditKind)> = want
            .into_iter()
            .map(|(site, path, kind)| (site, path.to_string(), kind))
            .collect();
        assert_eq!(declared(&tap), want, "{name}");
    }
}

#[test]
fn a_tap_that_does_not_check_the_response_records_no_lift() {
    let tap = WireTap::admitted();
    let raw = body(
        json!({"role": "assistant", "reasoning_content": "why"}),
        json!({"prompt_tokens_details": {"cached_tokens": 4}}),
    );

    declare_response_lifts(Some(&tap), &raw, ReasoningDialect::DeepSeek, false);

    assert_eq!(declared(&tap), []);
}

/// Mirrors the stream reader: every frame is folded into the tap and its
/// lifts declared. 70k frames put three declarations per frame past the
/// diff's node budget, so a register that grew per frame would truncate the
/// check on its own.
#[test]
fn a_long_reasoning_stream_declares_each_lift_once() {
    use routectl_core::wire_check::{Assembled, LaneClass, StreamExit, diff};

    let tap = WireTap::checking_response(IngressDialect::Chat);
    let frame = chunk(json!({"reasoning_content": "w"})).to_string();
    let close = json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]});

    for _ in 0..70_000 {
        crate::wire_declare::push_frame(Some(&tap), "", &frame);
        let raw: Value = serde_json::from_str(&frame).unwrap();
        declare_response_lifts(Some(&tap), &raw, ReasoningDialect::DeepSeek, true);
    }
    crate::wire_declare::push_frame(Some(&tap), "", &close.to_string());
    crate::wire_declare::push_frame(Some(&tap), "", "[DONE]");

    let Some(Assembled::Complete(document)) = tap.finish_response_stream(StreamExit::Ended) else {
        panic!("the stream must assemble");
    };
    let contents = tap.take_response();
    let edits = contents.edits(Leg::Response);
    let outcome = diff(&document, &document, LaneClass::Fidelity, edits);
    assert!(!outcome.truncated, "the check must not stop at its budget");
    assert_eq!(edits.len(), 3);
}

/// One usage object through the complete normalizer and through a terminal
/// stream chunk: `(complete write total, stream write total)`.
fn cache_write_totals(usage: &Value) -> (Option<u32>, Option<u32>) {
    let complete = super::normalize(
        "t",
        json!({"id": "c", "model": "m",
               "choices": [{"index": 0, "finish_reason": "stop",
                            "message": {"role": "assistant", "content": "x"}}],
               "usage": usage}),
        ReasoningDialect::OpenAi,
    )
    .expect("complete normalize")
    .usage
    .expect("complete usage");
    let chunk = json!({"id": "c", "model": "m", "choices": [], "usage": usage}).to_string();
    let stream =
        crate::openai_compat::sse::parse_event("t", &chunk, ReasoningDialect::OpenAi, &mut 0)
            .expect("chunk parse")
            .expect("chunk present")
            .usage
            .expect("stream usage");
    (
        complete.cache_creation_input_tokens,
        stream.cache_creation_input_tokens,
    )
}

#[test]
fn cache_write_total_lifts_equally_on_complete_and_stream() {
    let base = || json!({"prompt_tokens": 100, "completion_tokens": 5, "total_tokens": 105});
    let with = |extra: Value| {
        let mut usage = base();
        for (k, v) in extra.as_object().expect("object") {
            usage[k] = v.clone();
        }
        usage
    };
    let rows: [(&str, Value, Option<u32>); 4] = [
        (
            "cache_write_tokens becomes the write total",
            with(json!({"prompt_tokens_details": {"cache_write_tokens": 60, "cached_tokens": 0}})),
            Some(60),
        ),
        (
            "observed zero write stays zero",
            with(json!({"prompt_tokens_details": {"cache_write_tokens": 0}})),
            Some(0),
        ),
        (
            "prompt_cache_miss_tokens alone is never a write",
            with(json!({"prompt_cache_hit_tokens": 20, "prompt_cache_miss_tokens": 80})),
            None,
        ),
        ("no write field stays absent", base(), None),
    ];

    for (name, usage, want) in rows {
        assert_eq!(cache_write_totals(&usage), (want, want), "{name}");
    }
}

/// What the wire check reports for a Chat upstream whose usage reports
/// reasoning only inside `completion_tokens_details`, against the body a
/// Chat client gets back: the lifted top-level count, and every detail
/// member as sent. Declared, nothing is reported; undeclared, the added
/// count is; a second change beside it is reported either way.
#[test]
fn the_wire_check_explains_the_lifted_reasoning_count_and_only_it() {
    use routectl_core::wire_check::{LaneClass, PathClass, diff};

    // Arrange
    let usage = json!({"prompt_tokens": 10, "completion_tokens": 20, "total_tokens": 30,
                       "prompt_cache_hit_tokens": 4, "prompt_cache_miss_tokens": 6,
                       "completion_tokens_details": {"reasoning_tokens": 7}});
    let upstream = body(json!({"role": "assistant", "content": "x"}), usage);
    let mut client = upstream.clone();
    client["usage"]["reasoning_tokens"] = json!(7);
    client["usage"]["cache_read_input_tokens"] = json!(4);
    let mut client_with_other_change = client.clone();
    client_with_other_change["usage"]["prompt_cache_miss_tokens"] = json!(0);
    let tap = WireTap::checking_response(IngressDialect::Chat);
    declare_response_lifts(Some(&tap), &upstream, ReasoningDialect::DeepSeek, false);
    let contents = tap.take_response();
    let edits = contents.edits(Leg::Response);
    let findings = |output: &Value, edits: &[_]| -> Vec<(String, PathClass)> {
        diff(&upstream, output, LaneClass::Fidelity, edits)
            .findings
            .into_iter()
            .map(|f| (f.path.as_str().to_string(), f.class))
            .collect()
    };
    let without_reasoning: Vec<_> = edits
        .iter()
        .filter(|e| e.site() != EditSite::UsageCountLift)
        .cloned()
        .collect();

    // Act
    let declared = findings(&client, edits);
    let undeclared = findings(&client, &without_reasoning);
    let control = findings(&client_with_other_change, edits);

    // Assert
    assert_eq!(declared, []);
    assert_eq!(
        undeclared,
        [("/usage/reasoning_tokens".to_string(), PathClass::Added)]
    );
    assert_eq!(
        control,
        [(
            "/usage/prompt_cache_miss_tokens".to_string(),
            PathClass::Changed
        )]
    );
}

/// The reasoning findings the wire check reports for one upstream answer
/// whose reasoning sits under `reasoning`, against the Chat body routectl
/// builds from it on the DeepSeek dialect: `(declared, undeclared)`, the
/// second with every response edit withheld.
fn reasoning_findings_for_upstream_reasoning(streamed: bool) -> (Vec<String>, Vec<String>) {
    use routectl_core::wire_check::{
        Assembled, LaneClass, SseFrame, StreamAssembler, StreamExit, diff,
    };

    let dialect = ReasoningDialect::DeepSeek;
    let tap = WireTap::checking_response(IngressDialect::Chat);
    let (upstream, client) = if streamed {
        let frames = [
            json!({"id": "c", "model": "m",
                   "choices": [{"index": 0, "delta": {"role": "assistant", "reasoning": "weigh "}}]}),
            json!({"id": "c", "model": "m",
                   "choices": [{"index": 0, "delta": {"reasoning": "the options"}}]}),
            json!({"id": "c", "model": "m",
                   "choices": [{"index": 0, "delta": {"content": "x"}, "finish_reason": "stop"}]}),
        ];
        let mut client = StreamAssembler::new(IngressDialect::Chat);
        let mut reasoning_index = 0;
        for frame in &frames {
            let data = frame.to_string();
            crate::wire_declare::push_frame(Some(&tap), "", &data);
            declare_response_lifts(Some(&tap), frame, dialect, true);
            let rendered =
                crate::openai_compat::sse::parse_event("t", &data, dialect, &mut reasoning_index)
                    .expect("chunk parse")
                    .expect("chunk present");
            client.push(SseFrame::new(
                None,
                &serde_json::to_string(&rendered).expect("chunk serializes"),
            ));
        }
        crate::wire_declare::push_frame(Some(&tap), "", "[DONE]");
        client.push(SseFrame::new(None, "[DONE]"));
        let Some(Assembled::Complete(upstream)) = tap.finish_response_stream(StreamExit::Ended)
        else {
            panic!("the upstream stream must assemble");
        };
        let Assembled::Complete(client) = client.finish(StreamExit::Ended) else {
            panic!("the client stream must assemble");
        };
        (upstream, client)
    } else {
        let upstream = json!({"id": "c", "model": "m",
                              "choices": [{"index": 0, "finish_reason": "stop",
                                           "message": {"role": "assistant", "content": "x",
                                                       "reasoning": "weigh the options"}}]});
        declare_response_lifts(Some(&tap), &upstream, dialect, false);
        let rendered =
            super::normalize("t", upstream.clone(), dialect).expect("complete normalize");
        (
            upstream,
            serde_json::to_value(&rendered).expect("response serializes"),
        )
    };
    let contents = tap.take_response();
    let findings = |edits: &[_]| -> Vec<String> {
        diff(&upstream, &client, LaneClass::Fidelity, edits)
            .findings
            .into_iter()
            .map(|f| f.path.as_str().to_string())
            .filter(|path| path.starts_with("/choices/0/message/reasoning"))
            .collect()
    };
    (findings(contents.edits(Leg::Response)), findings(&[]))
}

/// An upstream that answers under `reasoning`, lifted into
/// `reasoning_details` by the DeepSeek dialect, leaves no undeclared
/// reasoning difference: a stream keeps `reasoning` beside the added array,
/// a complete body moves it there. Without the declarations, exactly those
/// changes are reported.
#[test]
fn the_wire_check_explains_reasoning_lifted_from_upstream_reasoning() {
    let rows: [(&str, bool, &[&str]); 2] = [
        ("stream", true, &["/choices/0/message/reasoning_details"]),
        (
            "complete",
            false,
            &[
                "/choices/0/message/reasoning",
                "/choices/0/message/reasoning_details",
            ],
        ),
    ];
    for (name, streamed, undeclared_want) in rows {
        // Act
        let (declared, mut undeclared) = reasoning_findings_for_upstream_reasoning(streamed);

        // Assert
        assert_eq!(declared, Vec::<String>::new(), "{name}");
        undeclared.sort();
        undeclared.dedup();
        assert_eq!(undeclared, undeclared_want, "{name}");
    }
}
