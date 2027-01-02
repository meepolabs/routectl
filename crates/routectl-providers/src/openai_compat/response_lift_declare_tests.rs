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
use crate::openai_compat::dialects::StreamedReasoning;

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
    let rows: [LiftRow; 16] = [
        (
            "default dialect, whose lifted replies are never compared",
            body(reasoning.clone(), no_usage.clone()),
            ReasoningDialect::OpenAi,
            false,
            vec![],
        ),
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
            ReasoningDialect::Passthrough,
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
            ReasoningDialect::Passthrough,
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

/// The findings under any choice's reasoning members when `client` is
/// compared with `upstream` under `edits`.
fn reasoning_findings(
    upstream: &Value,
    client: &Value,
    edits: &[routectl_core::wire_check::DeclaredEdit],
) -> Vec<String> {
    use routectl_core::wire_check::{LaneClass, diff};

    let mut findings: Vec<String> = diff(upstream, client, LaneClass::Fidelity, edits)
        .findings
        .into_iter()
        .map(|f| f.path.as_str().to_string())
        .filter(|path| {
            path.split('/')
                .nth(4)
                .is_some_and(|key| key.starts_with("reasoning"))
        })
        .collect();
    findings.sort();
    findings.dedup();
    findings
}

/// Assert the reasoning findings with the response edits declared and
/// with them withheld.
fn assert_reasoning_findings(
    name: &str,
    (declared, undeclared): (Vec<String>, Vec<String>),
    want_declared: &[&str],
    want_undeclared: &[&str],
) {
    assert_eq!(declared, want_declared, "{name}: declared");
    assert_eq!(undeclared, want_undeclared, "{name}: undeclared");
}

/// The reasoning findings for one complete upstream body against the Chat
/// body routectl builds from it: `(declared, undeclared)`.
fn complete_body_findings(
    upstream: &Value,
    dialect: ReasoningDialect,
) -> (Vec<String>, Vec<String>) {
    let tap = WireTap::checking_response(IngressDialect::Chat);
    declare_response_lifts(Some(&tap), upstream, dialect, false);
    let rendered = super::normalize("t", upstream.clone(), dialect).expect("complete normalize");
    let client = serde_json::to_value(&rendered).expect("response serializes");
    let contents = tap.take_response();
    (
        reasoning_findings(upstream, &client, contents.edits(Leg::Response)),
        reasoning_findings(upstream, &client, &[]),
    )
}

/// The reasoning findings for an upstream stream of `deltas` against the
/// Chat stream routectl renders from it: `(declared, undeclared)`.
fn stream_findings(deltas: &[Value], dialect: ReasoningDialect) -> (Vec<String>, Vec<String>) {
    use routectl_core::wire_check::{Assembled, SseFrame, StreamAssembler, StreamExit};

    let tap = WireTap::checking_response(IngressDialect::Chat);
    let mut client = StreamAssembler::new(IngressDialect::Chat);
    let mut reasoning = StreamedReasoning::default();
    let last = deltas.len().saturating_sub(1);
    for (position, delta) in deltas.iter().enumerate() {
        let finish = if position == last {
            json!("stop")
        } else {
            Value::Null
        };
        let frame = json!({"id": "c", "model": "m",
                           "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]});
        let data = frame.to_string();
        crate::wire_declare::push_frame(Some(&tap), "", &data);
        declare_response_lifts(Some(&tap), &frame, dialect, true);
        let rendered = crate::openai_compat::sse::parse_event_capturing(
            "t",
            &data,
            dialect,
            &mut reasoning,
            true,
        )
        .expect("chunk parse")
        .expect("chunk present");
        let rendered = serde_json::to_string(&rendered).expect("chunk serializes");
        client.push(SseFrame::new(None, &rendered));
    }
    crate::wire_declare::push_frame(Some(&tap), "", "[DONE]");
    client.push(SseFrame::new(None, "[DONE]"));
    let Some(Assembled::Complete(upstream)) = tap.finish_response_stream(StreamExit::Ended) else {
        panic!("the upstream stream must assemble");
    };
    let Assembled::Complete(client) = client.finish(StreamExit::Ended) else {
        panic!("the client stream must assemble");
    };
    let contents = tap.take_response();
    (
        reasoning_findings(&upstream, &client, contents.edits(Leg::Response)),
        reasoning_findings(&upstream, &client, &[]),
    )
}

/// One stream row: its name, the upstream deltas, and the reasoning
/// findings expected with the edits declared and withheld.
type StreamRow = (
    &'static str,
    Vec<Value>,
    &'static [&'static str],
    &'static [&'static str],
);

/// One complete-body row: its name, the message's reasoning members, the
/// dialect, and the reasoning findings expected declared and withheld.
type CompleteRow = (
    &'static str,
    Value,
    ReasoningDialect,
    &'static [&'static str],
    &'static [&'static str],
);

/// A streamed answer under `reasoning`, lifted into `reasoning_details` by
/// the DeepSeek dialect while `reasoning` stays, leaves no undeclared
/// reasoning difference; withheld, the added array is reported. Text under
/// `reasoning_content` that a non-empty `reasoning` beside it discards
/// stays a finding.
#[test]
fn the_wire_check_explains_a_streamed_reasoning_lift_and_only_it() {
    let rows: [StreamRow; 2] = [
        (
            "reasoning over two chunks",
            vec![
                json!({"role": "assistant", "reasoning": "weigh "}),
                json!({"reasoning": "the options"}),
                json!({"content": "x"}),
            ],
            &[],
            &["/choices/0/message/reasoning_details"],
        ),
        (
            "reasoning_content beside reasoning",
            vec![
                json!({"role": "assistant", "reasoning": "a", "reasoning_content": "b"}),
                json!({"content": "x"}),
            ],
            &["/choices/0/message/reasoning_content"],
            &[
                "/choices/0/message/reasoning_content",
                "/choices/0/message/reasoning_details",
            ],
        ),
    ];
    for (name, deltas, want_declared, want_undeclared) in rows {
        // Act
        let findings = stream_findings(&deltas, ReasoningDialect::DeepSeek);

        // Assert
        assert_reasoning_findings(name, findings, want_declared, want_undeclared);
    }
}

/// A complete body loses `reasoning` whenever the coalesce or the lift
/// takes it: under a lifting dialect always, and on any dialect when it is
/// null with no `reasoning_content` to fill it; a null `reasoning` that
/// `reasoning_content` fills is rewritten; a null `reasoning_content` is
/// always dropped. Each such removal is declared, and withheld it is
/// reported. Any non-null `reasoning_content` other than `""` discarded
/// beside a non-null `reasoning`, on any choice, stays a finding.
#[test]
fn the_wire_check_explains_each_reasoning_key_a_complete_body_loses() {
    use ReasoningDialect::{DeepSeek, Passthrough};

    const R: &str = "/choices/0/message/reasoning";
    const RC: &str = "/choices/0/message/reasoning_content";
    const DETAILS: &str = "/choices/0/message/reasoning_details";
    let rows: [CompleteRow; 17] = [
        (
            "lifted reasoning",
            json!({"reasoning": "why"}),
            DeepSeek,
            &[],
            &[R, DETAILS],
        ),
        (
            "empty reasoning, lifting",
            json!({"reasoning": ""}),
            DeepSeek,
            &[],
            &[R],
        ),
        (
            "null reasoning, lifting",
            json!({"reasoning": null}),
            DeepSeek,
            &[],
            &[R],
        ),
        (
            "null reasoning, non-lifting",
            json!({"reasoning": null}),
            Passthrough,
            &[],
            &[R],
        ),
        (
            "empty reasoning, non-lifting",
            json!({"reasoning": ""}),
            Passthrough,
            &[],
            &[],
        ),
        (
            "null reasoning beside reasoning_content, lifting",
            json!({"reasoning": null, "reasoning_content": "why"}),
            DeepSeek,
            &[],
            &[R, RC, DETAILS],
        ),
        (
            "null reasoning filled from reasoning_content, non-lifting",
            json!({"reasoning": null, "reasoning_content": "why"}),
            Passthrough,
            &[],
            &[R, RC],
        ),
        (
            "null reasoning_content",
            json!({"reasoning_content": null}),
            Passthrough,
            &[],
            &[RC],
        ),
        (
            "reasoning_content beside empty reasoning, lifting",
            json!({"reasoning": "", "reasoning_content": "why"}),
            DeepSeek,
            &[RC],
            &[R, RC],
        ),
        (
            "reasoning_content beside reasoning",
            json!({"reasoning": "a", "reasoning_content": "b"}),
            Passthrough,
            &[RC],
            &[RC],
        ),
        (
            "empty reasoning_content beside reasoning",
            json!({"reasoning": "a", "reasoning_content": ""}),
            Passthrough,
            &[],
            &[RC],
        ),
        (
            "object reasoning_content beside reasoning",
            json!({"reasoning": "a", "reasoning_content": {"text": "b"}}),
            Passthrough,
            &[RC],
            &[RC],
        ),
        (
            "array reasoning_content beside reasoning",
            json!({"reasoning": "a", "reasoning_content": ["b"]}),
            Passthrough,
            &[RC],
            &[RC],
        ),
        (
            "number reasoning_content beside reasoning",
            json!({"reasoning": "a", "reasoning_content": 42}),
            Passthrough,
            &[RC],
            &[RC],
        ),
        (
            "boolean reasoning_content beside empty reasoning",
            json!({"reasoning": "", "reasoning_content": false}),
            Passthrough,
            &[RC],
            &[RC],
        ),
        (
            "object reasoning_content beside lifted reasoning",
            json!({"reasoning": "a", "reasoning_content": {"text": "b"}}),
            DeepSeek,
            &[RC],
            &[R, RC, DETAILS],
        ),
        (
            "number reasoning_content beside empty reasoning, lifting",
            json!({"reasoning": "", "reasoning_content": 42}),
            DeepSeek,
            &[RC],
            &[R, RC],
        ),
    ];
    for (name, reasoning, dialect, want_declared, want_undeclared) in rows {
        // Arrange
        let mut message = json!({"role": "assistant", "content": "x"});
        message
            .as_object_mut()
            .expect("object")
            .extend(reasoning.as_object().expect("object").clone());
        let upstream = json!({"id": "c", "model": "m",
                              "choices": [{"index": 0, "finish_reason": "stop", "message": message}]});

        // Act
        let findings = complete_body_findings(&upstream, dialect);

        // Assert
        let name = format!("{name} ({dialect:?})");
        assert_reasoning_findings(&name, findings, want_declared, want_undeclared);
    }
}

/// The `reasoning_content` declaration names every choice, so a choice
/// whose `reasoning_content` value is discarded keeps it from being
/// declared even when another choice only drops a null one; an empty
/// string discarded the same way loses nothing and is declared.
#[test]
fn reasoning_content_discarded_on_one_choice_stays_a_finding_beside_a_null_drop() {
    let rows: [(&str, Value, &[&str]); 3] = [
        (
            "text",
            json!("b"),
            &[
                "/choices/0/message/reasoning_content",
                "/choices/1/message/reasoning_content",
            ],
        ),
        (
            "object",
            json!({"text": "b"}),
            &[
                "/choices/0/message/reasoning_content",
                "/choices/1/message/reasoning_content",
            ],
        ),
        ("empty string", json!(""), &[]),
    ];
    for (name, discarded, want) in rows {
        // Arrange
        let upstream = json!({"id": "c", "model": "m", "choices": [
            {"index": 0, "finish_reason": "stop",
             "message": {"role": "assistant", "content": "x", "reasoning_content": null}},
            {"index": 1, "finish_reason": "stop",
             "message": {"role": "assistant", "content": "y", "reasoning": "a",
                         "reasoning_content": discarded}}
        ]});

        // Act
        let (declared, _) = complete_body_findings(&upstream, ReasoningDialect::Passthrough);

        // Assert
        assert_eq!(declared, want, "{name}");
    }
}
