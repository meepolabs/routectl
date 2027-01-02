//! What a key derived at arrival turns on in the readers that use it as a
//! key: the context anchor, and the calibration cohort on the complete and
//! streamed paths and after a rebuild from the ledger. Each case sends real
//! requests with no conversation id through `ingress_handle`, beside the same
//! requests on an unsalted daemon, which stay keyless.

use routectl_core::Usage;

use super::*;
use crate::handlers::ingress_handle::opening_rig::{
    Script, Upstream, build, expected_anchor, openai_stream, raw_estimate, send_as,
    session_headers, translated_config,
};

/// A translated stream with no upstream opener, so a second turn's opening
/// can only come from an anchor the first turn published.
async fn streamed_rig(upstream: &Upstream, salted: bool, prompt: u64) -> Rig {
    upstream.mount(
        "/compat/v1/chat/completions",
        "",
        Script::sse(openai_stream(Some(prompt))),
    );
    Rig::new(
        build(translated_config(upstream.base(), "glm-4.6")).await,
        salted,
    )
}

const STREAM_PROMPT: u64 = 31_337;

fn streamed(messages: &[Value]) -> Value {
    json!({"model": "claude-opus", "max_tokens": 256, "stream": true,
           "system": SYSTEM, "messages": messages})
}

fn first_turn() -> Value {
    streamed(&[json!({"role": "user", "content": OPENING})])
}

fn second_turn() -> Value {
    streamed(&[
        json!({"role": "user", "content": OPENING}),
        json!({"role": "assistant", "content": REPLY}),
        json!({"role": "user", "content": FOLLOW_UP}),
    ])
}

async fn stream_turn(rig: &Rig, body: &Value, request_id: &str) -> u64 {
    let turn = send_as(
        &rig.state,
        crate::ingress::anthropic::AnthropicIngress,
        session_headers(None),
        body,
        Some(request_id),
    )
    .await;
    assert_eq!(turn.status, StatusCode::OK, "{}", turn.raw);
    turn.opening_input()
}

// ---------------------------------------------------------- context anchor

#[tokio::test]
async fn a_derived_key_anchors_the_next_turn_and_a_keyless_one_does_not() {
    // Arrange
    let anchored = expected_anchor(&first_turn(), &second_turn(), STREAM_PROMPT);
    let raw = raw_estimate(&second_turn());
    assert_ne!(anchored, raw, "premise: the fixture separates the tiers");

    for (salted, expected) in [(true, anchored), (false, raw)] {
        let upstream = Upstream::start().await;
        let rig = streamed_rig(&upstream, salted, STREAM_PROMPT).await;

        // Act
        stream_turn(&rig, &first_turn(), "a1").await;
        let opening = stream_turn(&rig, &second_turn(), "a2").await;

        // Assert
        assert_eq!(opening, expected, "salted={salted}");
        assert_eq!(
            rig.state.context_anchors.len(),
            usize::from(salted),
            "salted={salted}"
        );
    }
}

// ---------------------------------------------------- calibration cohort

/// Reports a cache-inclusive prompt total 1.5x the router's own estimate
/// of each request, so every completion is admissible calibration evidence.
struct UsageEcho;

#[async_trait::async_trait]
impl Provider for UsageEcho {
    fn id(&self) -> &'static str {
        "usage-echo"
    }
    fn normalize_request(&self, _: &ChatRequest) -> Result<Value> {
        Ok(json!({}))
    }
    fn normalize_response(&self, _: Value) -> Result<ChatResponse> {
        Err(Error::normalize_response("usage-echo", "unused"))
    }
    async fn complete(&self, req: ChatRequest) -> Result<ChatResponse> {
        let prompt = routectl_router::estimate_total_tokens(&req) * 3 / 2;
        let prompt = u32::try_from(prompt).expect("fixture prompt fits u32");
        let mut resp = ok_response(req.model);
        resp.usage = Some(Usage {
            prompt_tokens: prompt,
            completion_tokens: 1,
            total_tokens: prompt + 1,
            ..Usage::default()
        });
        Ok(resp)
    }
    async fn stream(&self, _: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        Err(Error::normalize_response("usage-echo", "unused"))
    }
}

/// Three conversations of three turns each: past the lane's sample floor,
/// and exactly at its distinct-cohort floor only when each conversation is
/// its own cohort.
const CALIBRATION_OPENINGS: [&str; 3] = [OPENING, OTHER_OPENING, "Review the retry policy."];

/// A rig over a [`UsageEcho`] lane after every calibration conversation has
/// run through `format`, and the sessions its rows recorded.
async fn calibrated_rig(
    format: Format,
    salted: bool,
) -> (Rig, std::collections::BTreeSet<Option<String>>) {
    let rig = Rig::new(usage_echo_router(), salted);
    for (i, opening) in CALIBRATION_OPENINGS.iter().enumerate() {
        for turn in 0..3 {
            let id = format!("c{i}-{turn}");
            let body = format.body(opening, turn > 0);
            rig.send(format, json_headers(&[]), &body, &id).await;
        }
    }
    let rows = rig.rows(9).await;
    for (id, _, extra) in &rows {
        assert_eq!(
            mark(extra),
            salted.then_some(DERIVED_MARK),
            "{format:?} {id}"
        );
    }
    (rig, rows.into_iter().map(|r| r.1).collect())
}

fn usage_echo_router() -> Router {
    let entry = ProviderEntry::anthropic_api("literal:k");
    router_over(entry, Arc::new(UsageEcho))
}

fn echo_lane_correction(router: &Router) -> Option<u64> {
    router.calibrated_estimate("anthropic-api", "upstream", 1_000)
}

#[tokio::test]
async fn derived_keys_count_as_distinct_calibration_cohorts() {
    for format in FORMATS {
        for salted in [true, false] {
            // Act
            let (rig, sessions) = calibrated_rig(format, salted).await;

            // Assert
            let router = rig.state.router.load();
            assert_eq!(
                router.calibration_sample_counts_for_tests(),
                [("anthropic-api".to_owned(), "upstream".to_owned(), 9)],
                "control: every sample landed in one lane, {format:?} salted={salted}"
            );
            let corrected = echo_lane_correction(&router);
            if salted {
                assert_eq!(sessions.len(), 3, "{format:?}: {sessions:?}");
                assert!(
                    corrected.is_some_and(|c| c > 1_000),
                    "{format:?}: {corrected:?}"
                );
            } else {
                assert_eq!(sessions, [None].into(), "{format:?}");
                assert_eq!(corrected, None, "one keyless cohort never calibrates");
            }
        }
    }
}

#[tokio::test]
async fn streamed_derived_keys_count_as_distinct_calibration_cohorts() {
    // The reported total stays within the accepted ratio of every opening's
    // own estimate.
    let prompt = raw_estimate(&first_turn()) * 3 / 2;
    for salted in [true, false] {
        // Arrange
        let upstream = Upstream::start().await;
        let rig = streamed_rig(&upstream, salted, prompt).await;

        // Act
        for (i, opening) in CALIBRATION_OPENINGS.iter().enumerate() {
            let body = streamed(&[json!({"role": "user", "content": opening})]);
            for turn in 0..3 {
                stream_turn(&rig, &body, &format!("s{i}-{turn}")).await;
            }
        }

        // Assert
        let rows = rig.rows(9).await;
        assert!(rows.iter().all(|r| r.1.is_some() == salted), "{rows:?}");
        let router = rig.state.router.load();
        assert_eq!(
            router.calibration_sample_counts_for_tests(),
            [("openai-compat".to_owned(), "glm-4.6".to_owned(), 9)],
            "control: every sample landed in one lane, salted={salted}"
        );
        let corrected = router.calibrated_estimate("openai-compat", "glm-4.6", 1_000);
        assert_eq!(corrected.is_some(), salted, "{corrected:?}");
    }
}

#[tokio::test]
async fn a_rebuild_restores_the_cohorts_the_live_store_recorded() {
    for salted in [true, false] {
        // Arrange
        let (rig, _) = calibrated_rig(Format::Chat, salted).await;
        let rebuilt = usage_echo_router();

        // Act
        let summary = crate::server::calibration_rebuild::warm_calibration_from_ledger(
            &routectl_usage::open(&rig.ledger),
            &rebuilt,
        );

        // Assert
        assert_eq!(summary.accepted, 9, "control: salted={salted}");
        let live = echo_lane_correction(&rig.state.router.load());
        assert_eq!(live.is_some(), salted, "control: {live:?}");
        assert_eq!(echo_lane_correction(&rebuilt), live, "salted={salted}");
    }
}
