use super::*;
use routectl_core::ChatResponse;
use routectl_core::capability::{
    CACHE_HIT, PROMPT_CACHING, SCHEMA_MISMATCH, SCHEMA_PARSE, SEARCH_ABSENT_FORCED, SEARCH_BLOCKS,
    STRUCTURED_OUTPUT, SignalTier, THINKING, THINKING_BLOCKS, WEB_SEARCH,
};
use serde_json::{Value, json};

const DEGRADED_FIXTURE: &str =
    include_str!("../tests/fixtures/capability_degraded_provisional.json");

fn chat_response(value: Value) -> ChatResponse {
    serde_json::from_value(value).expect("valid ChatResponse json")
}

fn degraded_case(name: &str) -> ChatResponse {
    let fixture: Value =
        serde_json::from_str(DEGRADED_FIXTURE).expect("valid degraded fixture json");
    serde_json::from_value(fixture["cases"][name].clone())
        .unwrap_or_else(|e| panic!("case {name} deserializes to ChatResponse: {e}"))
}

fn gate_response(finish: Option<&str>) -> ChatResponse {
    let mut choice = json!({"index": 0, "message": {"role": "assistant", "content": "ok"}});
    if let Some(reason) = finish {
        choice["finish_reason"] = json!(reason);
    }
    chat_response(json!({ "choices": [choice] }))
}

fn strict_ctx(required_keys: &[&str]) -> DetectorContext {
    DetectorContext {
        strict_output_requested: true,
        requested_schema_required_keys: required_keys.iter().map(|k| (*k).to_string()).collect(),
        ..Default::default()
    }
}

const fn verified_obs(
    capability_key: &'static str,
    evidence_class: &'static str,
) -> CapabilityObservation {
    CapabilityObservation {
        capability_key,
        evidence_class,
        direction: ObservationDirection::Verified,
        tier: SignalTier::SelfIdentifying,
    }
}

const fn suspect_obs(
    capability_key: &'static str,
    evidence_class: &'static str,
) -> CapabilityObservation {
    CapabilityObservation {
        capability_key,
        evidence_class,
        direction: ObservationDirection::SuspectAbsence,
        tier: SignalTier::Inferred,
    }
}

// --- clean-stop gate: per-token accept / reject -------------------------

#[test]
fn gate_accepts_each_clean_stop_token() {
    for token in ["stop", "tool_calls", "pause_turn"] {
        assert!(
            clean_stop_choice(&gate_response(Some(token))).is_some(),
            "gate should accept {token}"
        );
    }
}

#[test]
fn gate_rejects_length_and_content_filter() {
    assert!(clean_stop_choice(&gate_response(Some("length"))).is_none());
    assert!(clean_stop_choice(&gate_response(Some("content_filter"))).is_none());
}

#[test]
fn gate_rejects_absent_finish_reason() {
    assert!(clean_stop_choice(&gate_response(None)).is_none());
}

#[test]
fn gate_fails_closed_on_unknown_tokens() {
    for token in ["provider_specific_halt", "error", "incomplete", "STOP", ""] {
        assert!(
            clean_stop_choice(&gate_response(Some(token))).is_none(),
            "gate should reject unknown token {token:?}"
        );
    }
}

#[test]
fn gate_rejects_refusal_on_a_clean_token() {
    let resp = chat_response(json!({
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": null, "refusal": "declined"},
            "finish_reason": "stop"
        }]
    }));
    assert!(clean_stop_choice(&resp).is_none());
}

/// A strict-output reply whose message holds a JSON body as a text part,
/// plus an optional trailing extra block. With a refusal block this is the
/// Responses dialect's mapping of an `output_text` beside a `refusal`
/// output content: text as a typed text part, the refusal as an
/// `Other { type: "refusal", refusal }` block, the whole message as parts.
fn strict_parts_reply(extra_block: Option<Value>) -> ChatResponse {
    let mut parts = vec![json!({"type": "text", "text": "{\"name\":\"ok\"}"})];
    parts.extend(extra_block);
    chat_response(json!({
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": parts},
            "finish_reason": "stop"
        }]
    }))
}

#[test]
fn refusal_content_block_is_never_read_as_structured_output_acceptance() {
    // Arrange
    let ctx = strict_ctx(&["name"]);
    let refusal = json!({"type": "refusal", "refusal": "declined"});
    let resp = strict_parts_reply(Some(refusal));

    // Act
    let observations = detect(&ctx, &resp);

    // Assert
    assert!(clean_stop_choice(&resp).is_none());
    assert!(
        observations.is_empty(),
        "a refusal block must close the gate, got {observations:?}"
    );
}

#[test]
fn strict_reply_without_extra_block_or_with_an_unknown_one_verifies() {
    let unknown = json!({"type": "x_unknown", "payload": 1});
    for (row, extra) in [("no extra block", None), ("unknown block", Some(unknown))] {
        // Arrange
        let resp = strict_parts_reply(extra);

        // Act
        let observations = detect(&strict_ctx(&["name"]), &resp);

        // Assert
        assert_eq!(
            observations,
            vec![verified_obs(STRUCTURED_OUTPUT, SCHEMA_PARSE)],
            "{row}: a clean strict reply verifies structured output"
        );
    }
}

#[test]
fn gate_requires_exactly_one_choice() {
    let two = chat_response(json!({
        "choices": [
            {"index": 0, "message": {"role": "assistant", "content": "a"}, "finish_reason": "stop"},
            {"index": 1, "message": {"role": "assistant", "content": "b"}, "finish_reason": "stop"}
        ]
    }));
    assert!(clean_stop_choice(&two).is_none());
    let zero = chat_response(json!({ "choices": [] }));
    assert!(clean_stop_choice(&zero).is_none());
}

// --- structured_output --------------------------------------------------

#[test]
fn structured_output_verified_when_required_keys_present() {
    let resp = chat_response(json!({
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": "{\"name\": \"x\", \"age\": 3}"},
            "finish_reason": "stop"
        }]
    }));
    assert_eq!(
        detect(&strict_ctx(&["name", "age"]), &resp),
        vec![verified_obs(STRUCTURED_OUTPUT, SCHEMA_PARSE)]
    );
}

/// A schema with no declared required keys gives a parseable body nothing to
/// check: parsing alone does not show the upstream enforced the schema, so it
/// is neither a verification nor a suspicion.
#[test]
fn structured_output_parseable_body_with_no_declared_required_keys_is_no_evidence() {
    for (row, body) in [
        ("object", "{\"anything\": 1}"),
        ("array", "[1, 2]"),
        ("scalar", "42"),
    ] {
        let resp = chat_response(json!({
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": body},
                "finish_reason": "stop"
            }]
        }));
        assert!(detect(&strict_ctx(&[]), &resp).is_empty(), "{row}");
    }
}

/// Prose under a schema with no declared required keys is still a suspected
/// absence: the no-key rule withholds only the parse-alone verification.
#[test]
fn structured_output_prose_with_no_declared_required_keys_is_still_suspect() {
    let resp = chat_response(json!({
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": "The answer is x."},
            "finish_reason": "stop"
        }]
    }));
    assert_eq!(
        detect(&strict_ctx(&[]), &resp),
        vec![suspect_obs(STRUCTURED_OUTPUT, SCHEMA_MISMATCH)]
    );
}

/// A JSON body the upstream split across text parts reads as one body.
#[test]
fn structured_output_verified_when_the_body_is_split_across_text_parts() {
    let resp = chat_response(json!({
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": [
                {"type": "text", "text": "{\"name\":"},
                {"type": "text", "text": "\"x\"}", "citations": [{"cited_text": "c"}]}
            ]},
            "finish_reason": "stop"
        }]
    }));
    assert_eq!(
        detect(&strict_ctx(&["name"]), &resp),
        vec![verified_obs(STRUCTURED_OUTPUT, SCHEMA_PARSE)]
    );
}

#[test]
fn structured_output_suspect_on_missing_required_key() {
    let resp = chat_response(json!({
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": "{\"name\": \"x\"}"},
            "finish_reason": "stop"
        }]
    }));
    assert_eq!(
        detect(&strict_ctx(&["name", "age"]), &resp),
        vec![suspect_obs(STRUCTURED_OUTPUT, SCHEMA_MISMATCH)]
    );
}

#[test]
fn structured_output_suspect_on_prose_body() {
    let resp = chat_response(json!({
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": "The answer is x."},
            "finish_reason": "stop"
        }]
    }));
    assert_eq!(
        detect(&strict_ctx(&["name"]), &resp),
        vec![suspect_obs(STRUCTURED_OUTPUT, SCHEMA_MISMATCH)]
    );
}

#[test]
fn structured_output_no_observation_when_not_strict() {
    let resp = chat_response(json!({
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": "{\"name\": \"x\"}"},
            "finish_reason": "stop"
        }]
    }));
    assert!(detect(&DetectorContext::default(), &resp).is_empty());
}

#[test]
fn strict_tool_response_is_gated_but_not_verified() {
    // Anthropic-shape tool_use payload: gated (finish=tool_calls) but the
    // structured payload lives in the tool input, not verified in v1.
    let anthropic = chat_response(json!({
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": [{"type": "tool_use", "id": "t1", "name": "emit", "input": {"name": "x"}}]
            },
            "finish_reason": "tool_calls"
        }]
    }));
    assert!(detect(&strict_ctx(&["name"]), &anthropic).is_empty());

    // OpenAI-shape tool_calls: same treatment.
    let openai = chat_response(json!({
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": null,
                "tool_calls": [{"id": "t1", "type": "function", "function": {"name": "emit"}}]
            },
            "finish_reason": "tool_calls"
        }]
    }));
    assert!(detect(&strict_ctx(&["name"]), &openai).is_empty());
}

// --- web_search ---------------------------------------------------------

#[test]
fn web_search_verified_from_usage_server_tool_use() {
    let resp = chat_response(json!({
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": "done"},
            "finish_reason": "stop"
        }],
        "usage": {
            "prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15,
            "server_tool_use": {"web_search_requests": 2}
        }
    }));
    assert_eq!(
        detect(&DetectorContext::default(), &resp),
        vec![verified_obs(WEB_SEARCH, SEARCH_BLOCKS)]
    );
}

/// A clean reply holding one result block per entry of `contents`, and the
/// search count `counted` on its usage.
fn searched_reply(contents: &[Value], counted: u64) -> ChatResponse {
    let mut blocks = vec![json!({"type": "text", "text": "here"})];
    blocks.extend(contents.iter().map(|content| {
        json!({"type": "web_search_tool_result", "tool_use_id": "s1", "content": content})
    }));
    chat_response(json!({
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": blocks},
            "finish_reason": "stop"
        }],
        "usage": {
            "prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15,
            "server_tool_use": {"web_search_requests": counted}
        }
    }))
}

/// A list of results, an empty one included, shows that a search ran. A failed
/// search shows neither that the upstream can search nor that it ignored the
/// request to, so it hides the suspicion a forced search without any block
/// raises.
#[test]
fn a_search_result_block_is_evidence_by_what_it_holds() {
    let found = || json!([{"type": "web_search_result", "url": "https://example.com"}]);
    let failed = || json!({"type": "web_search_tool_result_error", "error_code": "unavailable"});
    let proof = || vec![verified_obs(WEB_SEARCH, SEARCH_BLOCKS)];
    let suspicion = || vec![suspect_obs(WEB_SEARCH, SEARCH_ABSENT_FORCED)];
    let rows = [
        ("results", vec![found()], 0, proof(), proof()),
        ("an empty list", vec![json!([])], 0, proof(), proof()),
        ("a failure", vec![failed()], 0, vec![], vec![]),
        (
            "failures alone",
            vec![failed(), failed()],
            0,
            vec![],
            vec![],
        ),
        ("no content", vec![Value::Null], 0, vec![], vec![]),
        (
            "a failure, then results",
            vec![failed(), found()],
            0,
            proof(),
            proof(),
        ),
        (
            "results, then a failure",
            vec![found(), failed()],
            0,
            proof(),
            proof(),
        ),
        (
            "a failure beside a counted search",
            vec![failed()],
            1,
            proof(),
            proof(),
        ),
        ("no block", vec![], 0, vec![], suspicion()),
    ];
    for (name, contents, counted, offered, forced) in rows {
        let reply = searched_reply(&contents, counted);
        for (forced_web_search, want) in [(false, offered), (true, forced)] {
            let ctx = DetectorContext {
                forced_web_search,
                ..Default::default()
            };
            assert_eq!(
                detect(&ctx, &reply),
                want,
                "{name}, forced={forced_web_search}"
            );
        }
    }
}

#[test]
fn web_search_suspect_when_forced_and_no_evidence() {
    let ctx = DetectorContext {
        forced_web_search: true,
        ..Default::default()
    };
    let resp = gate_response(Some("stop"));
    assert_eq!(
        detect(&ctx, &resp),
        vec![suspect_obs(WEB_SEARCH, SEARCH_ABSENT_FORCED)]
    );
}

#[test]
fn web_search_no_observation_on_auto_without_evidence() {
    // tool_choice=auto is not `forced_web_search`, so an absent search
    // never produces an observation.
    let resp = gate_response(Some("stop"));
    assert!(detect(&DetectorContext::default(), &resp).is_empty());
}

#[test]
fn web_search_zero_request_count_is_not_evidence() {
    let resp = chat_response(json!({
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": "done"},
            "finish_reason": "stop"
        }],
        "usage": {
            "prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15,
            "server_tool_use": {"web_search_requests": 0}
        }
    }));
    assert!(detect(&DetectorContext::default(), &resp).is_empty());
}

#[test]
fn web_search_ignores_unrelated_server_tool_counter() {
    // A positive count for a non-search server tool must not credit web
    // search -- the detector keys on the search-specific counter only.
    let resp = chat_response(json!({
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": "done"},
            "finish_reason": "stop"
        }],
        "usage": {
            "prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15,
            "server_tool_use": {"code_execution_requests": 3}
        }
    }));
    assert!(detect(&DetectorContext::default(), &resp).is_empty());
}

// --- prompt_caching -----------------------------------------------------

#[test]
fn prompt_caching_verified_on_cache_read() {
    let resp = chat_response(json!({
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": "done"},
            "finish_reason": "stop"
        }],
        "usage": {
            "prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15,
            "cache_read_input_tokens": 128
        }
    }));
    assert_eq!(
        detect(&DetectorContext::default(), &resp),
        vec![verified_obs(PROMPT_CACHING, CACHE_HIT)]
    );
}

#[test]
fn prompt_caching_verified_on_cache_creation_tokens() {
    let resp = chat_response(json!({
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": "done"},
            "finish_reason": "stop"
        }],
        "usage": {
            "prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15,
            "cache_creation_input_tokens": 64
        }
    }));
    assert_eq!(
        detect(&DetectorContext::default(), &resp),
        vec![verified_obs(PROMPT_CACHING, CACHE_HIT)]
    );
}

#[test]
fn prompt_caching_verified_on_per_ttl_breakdown() {
    let resp = chat_response(json!({
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": "done"},
            "finish_reason": "stop"
        }],
        "usage": {
            "prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15,
            "cache_creation": {"ephemeral_5m_input_tokens": 32}
        }
    }));
    assert_eq!(
        detect(&DetectorContext::default(), &resp),
        vec![verified_obs(PROMPT_CACHING, CACHE_HIT)]
    );
}

#[test]
fn prompt_caching_per_lifetime_breakdown_counts_any_positive_lifetime() {
    let rows = [
        (
            "30m only write",
            json!({"ephemeral_30m_input_tokens": 32}),
            vec![verified_obs(PROMPT_CACHING, CACHE_HIT)],
        ),
        (
            "all lifetimes zero",
            json!({"ephemeral_5m_input_tokens": 0, "ephemeral_30m_input_tokens": 0}),
            vec![],
        ),
    ];
    for (row, cache_creation, expected) in rows {
        let resp = chat_response(json!({
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": "done"},
                "finish_reason": "stop"
            }],
            "usage": {
                "prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15,
                "cache_creation": cache_creation
            }
        }));
        assert_eq!(
            detect(&DetectorContext::default(), &resp),
            expected,
            "{row}"
        );
    }
}

#[test]
fn prompt_caching_no_observation_on_zero_counters() {
    let resp = chat_response(json!({
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": "done"},
            "finish_reason": "stop"
        }],
        "usage": {
            "prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15,
            "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0
        }
    }));
    assert!(detect(&DetectorContext::default(), &resp).is_empty());
}

// --- thinking -----------------------------------------------------------

#[test]
fn thinking_verified_from_reasoning_details() {
    let ctx = DetectorContext {
        reasoning_requested: true,
        ..Default::default()
    };
    let resp = chat_response(json!({
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": "answer",
                "reasoning_details": [
                    {"type": "reasoning.text", "text": "step", "format": "anthropic-claude-v1"}
                ]
            },
            "finish_reason": "stop"
        }]
    }));
    assert_eq!(
        detect(&ctx, &resp),
        vec![verified_obs(THINKING, THINKING_BLOCKS)]
    );
}

#[test]
fn thinking_verified_from_reasoning_tokens() {
    let ctx = DetectorContext {
        reasoning_requested: true,
        ..Default::default()
    };
    let resp = chat_response(json!({
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": "answer"},
            "finish_reason": "stop"
        }],
        "usage": {
            "prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15,
            "reasoning_tokens": 40
        }
    }));
    assert_eq!(
        detect(&ctx, &resp),
        vec![verified_obs(THINKING, THINKING_BLOCKS)]
    );
}

#[test]
fn thinking_no_observation_when_requested_but_absent() {
    let ctx = DetectorContext {
        reasoning_requested: true,
        ..Default::default()
    };
    let resp = gate_response(Some("stop"));
    assert!(detect(&ctx, &resp).is_empty());
}

#[test]
fn thinking_no_observation_when_not_requested() {
    let resp = chat_response(json!({
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": "answer",
                "reasoning_details": [
                    {"type": "reasoning.text", "text": "step", "format": "anthropic-claude-v1"}
                ]
            },
            "finish_reason": "stop"
        }]
    }));
    assert!(detect(&DetectorContext::default(), &resp).is_empty());
}

// --- Clean-stop gate: every degraded case yields zero observations ------

#[test]
fn degraded_gate_failing_cases_yield_zero_under_maximal_intent() {
    // A context that would fire every detector -- to prove the gate, not a
    // sparse intent, is what zeroes these out.
    let maximal = DetectorContext {
        strict_output_requested: true,
        requested_schema_required_keys: vec!["answer".to_string()],
        forced_web_search: true,
        reasoning_requested: true,
        cache_requested: true,
    };
    for name in [
        "finish_length_plausible_body",
        "content_filter",
        "refusal",
        "missing_finish_reason",
        "truncated_but_parseable_json",
        "unknown_finish_reason",
    ] {
        let resp = degraded_case(name);
        assert!(
            detect(&maximal, &resp).is_empty(),
            "degraded case {name} must yield zero observations"
        );
    }
}

#[test]
fn degraded_non_strict_prose_yields_zero_on_a_clean_stop() {
    // This case passes the gate; zero observations come from the detectors
    // finding no requested-capability evidence under a neutral intent.
    let resp = degraded_case("non_strict_prose");
    assert!(clean_stop_choice(&resp).is_some());
    assert!(detect(&DetectorContext::default(), &resp).is_empty());
}

// --- census: the detectable-capability list covers every detector ---

/// A clean response on which every verified detector fires: a JSON body
/// carrying the required key, a web-search request count, a cache read, and
/// reasoning tokens.
fn every_detector_verified() -> (DetectorContext, ChatResponse) {
    let ctx = DetectorContext {
        strict_output_requested: true,
        requested_schema_required_keys: vec!["name".to_string()],
        reasoning_requested: true,
        ..Default::default()
    };
    let resp = chat_response(json!({
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": "{\"name\":\"ok\"}"},
            "finish_reason": "stop"
        }],
        "usage": {
            "prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15,
            "cache_read_input_tokens": 64,
            "reasoning_tokens": 40,
            "server_tool_use": {"web_search_requests": 1}
        }
    }));
    (ctx, resp)
}

/// A clean response on which every suspected-absence detector fires: a prose
/// body under a strict request, and a forced search with no evidence.
fn every_detector_suspect() -> (DetectorContext, ChatResponse) {
    let ctx = DetectorContext {
        strict_output_requested: true,
        forced_web_search: true,
        ..Default::default()
    };
    (ctx, gate_response(Some("stop")))
}

/// Every key a registered detector can emit is in the list an evidence reader
/// keys its lanes on, and every listed key has a registered detector: a key
/// missing from the list would have its evidence silently dropped.
#[test]
fn detectable_capabilities_is_exactly_the_set_the_detectors_emit() {
    // Arrange
    let (verified_ctx, verified_resp) = every_detector_verified();
    let (suspect_ctx, suspect_resp) = every_detector_suspect();
    let verified_choice = clean_stop_choice(&verified_resp).expect("clean verified fixture");

    // Act
    let verified: Vec<CapabilityObservation> = DETECTORS
        .iter()
        .enumerate()
        .map(|(index, detector)| {
            detector(&verified_ctx, verified_choice, verified_resp.usage.as_ref())
                .unwrap_or_else(|| panic!("registered detector {index} needs a firing fixture"))
        })
        .collect();
    let suspect = detect(&suspect_ctx, &suspect_resp);

    // Assert
    assert_eq!(detect(&verified_ctx, &verified_resp), verified);
    assert_eq!(suspect.len(), 2, "every suspect detector fires once");
    let emitted: std::collections::BTreeSet<&str> = verified
        .iter()
        .chain(&suspect)
        .map(|obs| obs.capability_key)
        .collect();
    let listed: std::collections::BTreeSet<&str> =
        DETECTABLE_CAPABILITIES.iter().copied().collect();
    assert_eq!(emitted, listed);
}
