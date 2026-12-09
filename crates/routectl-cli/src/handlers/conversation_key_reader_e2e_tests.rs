//! What a key derived at arrival turns on in the readers that use it as a
//! key: live K samples on the complete and streamed paths, the context
//! anchor, the calibration cohort, and the K rebuild from the ledger. Each
//! case sends a real request with no conversation id through
//! `ingress_handle`, beside the same request on an unsalted daemon, which
//! stays keyless.

use routectl_core::Usage;
use routectl_router::{KSessionKey, KSessionStore};

use super::*;
use crate::handlers::ingress_handle::opening_rig::{
    Script, Upstream, build, expected_anchor, openai_stream, raw_estimate, send_as,
    session_headers, translated_config,
};

/// The keys of every K window `store` holds, ordered for comparison.
fn k_keys(store: &KSessionStore) -> Vec<KSessionKey> {
    let mut keys: Vec<KSessionKey> = store.export_entries().into_iter().map(|e| e.0).collect();
    keys.sort_by(|a, b| a.session_key.cmp(&b.session_key));
    keys
}

fn live_k_keys(rig: &Rig) -> Vec<KSessionKey> {
    k_keys(&rig.state.router.load().k_session_store)
}

fn k_key(session: &str, provider_kind: &str, model: &str) -> KSessionKey {
    KSessionKey {
        session_key: session.to_owned(),
        provider_kind: provider_kind.to_owned(),
        model: model.to_owned(),
    }
}

// ---------------------------------------------------------- live K samples

#[tokio::test]
async fn a_completed_request_records_its_k_sample_under_the_derived_key() {
    for format in FORMATS {
        for salted in [true, false] {
            // Arrange
            let (rig, _) = Rig::recording(salted);

            // Act
            rig.send(
                format,
                json_headers(&[]),
                &format.body(OPENING, false),
                "t1",
            )
            .await;

            // Assert
            let rows = rig.rows(1).await;
            let expected = rows[0]
                .1
                .as_deref()
                .map(|session| vec![k_key(session, "anthropic-api", NICK)])
                .unwrap_or_default();
            assert_eq!(rows[0].1.is_some(), salted, "{format:?}: {rows:?}");
            assert_eq!(live_k_keys(&rig), expected, "{format:?} salted={salted}");
        }
    }
}

/// A translated stream with no upstream opener, so a second turn's opening
/// can only come from an anchor the first turn published.
async fn streamed_rig(upstream: &Upstream, salted: bool) -> Rig {
    upstream.mount(
        "/compat/v1/chat/completions",
        "",
        Script::sse(openai_stream(Some(STREAM_PROMPT))),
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

#[tokio::test]
async fn a_streamed_request_records_its_k_sample_under_the_derived_key() {
    for salted in [true, false] {
        // Arrange
        let upstream = Upstream::start().await;
        let rig = streamed_rig(&upstream, salted).await;

        // Act
        stream_turn(&rig, &first_turn(), "s1").await;

        // Assert
        let rows = rig.rows(1).await;
        assert_eq!(rows[0].1.is_some(), salted, "{rows:?}");
        let expected = rows[0]
            .1
            .as_deref()
            .map(|session| vec![k_key(session, "openai-compat", "glm")])
            .unwrap_or_default();
        assert_eq!(live_k_keys(&rig), expected, "salted={salted}");
    }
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
        let rig = streamed_rig(&upstream, salted).await;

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

#[tokio::test]
async fn derived_keys_count_as_distinct_calibration_cohorts() {
    for salted in [true, false] {
        // Arrange
        let entry = ProviderEntry::anthropic_api("literal:k");
        let rig = Rig::new(router_over(entry, Arc::new(UsageEcho)), salted);

        // Act
        for (i, opening) in CALIBRATION_OPENINGS.iter().enumerate() {
            for turn in 0..3 {
                let id = format!("c{i}-{turn}");
                rig.send(
                    Format::Chat,
                    json_headers(&[]),
                    &Format::Chat.body(opening, turn > 0),
                    &id,
                )
                .await;
            }
        }

        // Assert
        let rows = rig.rows(9).await;
        let sessions: std::collections::BTreeSet<_> = rows.iter().map(|r| r.1.clone()).collect();
        let router = rig.state.router.load();
        assert_eq!(
            router.calibration_lanes(),
            vec![("anthropic-api".to_owned(), "upstream".to_owned())],
            "control: every sample landed in one lane, salted={salted}"
        );
        let corrected = router.calibrated_estimate("anthropic-api", "upstream", 1_000);
        if salted {
            assert_eq!(sessions.len(), 3, "{rows:?}");
            assert!(corrected.is_some_and(|c| c > 1_000), "{corrected:?}");
        } else {
            assert_eq!(sessions, [None].into(), "{rows:?}");
            assert_eq!(corrected, None, "one keyless cohort never calibrates");
        }
    }
}

// --------------------------------------------------------------- K rebuild

#[tokio::test]
async fn the_k_rebuild_restores_the_derived_key_the_live_store_recorded() {
    for salted in [true, false] {
        // Arrange
        let (rig, _) = Rig::recording(salted);
        let body = Format::Chat.body(OPENING, false);
        rig.send(Format::Chat, json_headers(&[]), &body, "r1").await;
        let rows = rig.rows(1).await;
        assert_eq!(mark(&rows[0].2), salted.then_some(DERIVED_MARK), "{rows:?}");
        let rebuilt = KSessionStore::new();

        // Act
        crate::server::k_rebuild::warm_k_store_from_ledger(&rig.ledger, &rebuilt);

        // Assert
        let live = live_k_keys(&rig);
        assert_eq!(live.len(), usize::from(salted), "control: {live:?}");
        assert_eq!(k_keys(&rebuilt), live, "salted={salted}");
    }
}
