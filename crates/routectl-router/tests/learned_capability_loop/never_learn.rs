//! The never-learn cases: health-status errors, unresolvable rejections and
//! refusal texts on a status that is not a request fault must each record no
//! learned negative.

use super::anthropic_beta_repair::{
    KEPT, Lane, NICKNAME, Refusal, SURFACES, WireCall, beta_refusal, both_flags, capture,
};
use super::*;

// ---------------------------------------------------------------------------
// Leg 3: never-learn cases (health statuses).
// ---------------------------------------------------------------------------

#[tokio::test]
async fn health_status_errors_never_learn() {
    for status in [429u16, 500u16] {
        let a = upstream_server(vec![(status, health_body())]).await;
        let b = upstream_server(vec![(200, ok_body())]).await;
        let router = build_router(
            vec![
                Upstream::openai("m_a", "prov_a", &a.uri()),
                Upstream::openai("m_b", "prov_b", &b.uri()),
            ],
            "chain",
            &["m_a", "m_b"],
            48,
        )
        .await;

        let d = complete(&router, "chain").await;
        assert!(
            d.meta.learned_capabilities.is_empty(),
            "status {status} must not learn",
        );
        assert!(d.result.is_ok(), "status {status}: fall back to B");
        assert_eq!(d.meta.served_provider.as_deref(), Some("prov_b"));
    }
}

#[tokio::test]
async fn unresolvable_rejection_does_not_learn() {
    // A 400 whose `/error/param` is absent (a paramless `unsupported_value`)
    // names no capability the resolver can attribute -> no learn, and A is
    // never de-prioritized on the next request.
    let paramless = json!({
        "error": {
            "type": "invalid_request_error",
            "code": "unsupported_value",
            "message": "Unsupported value."
        }
    });
    let a = upstream_server(vec![(400, paramless)]).await;
    let b = upstream_server(vec![(200, ok_body())]).await;
    let router = build_router(
        vec![
            Upstream::openai("m_a", "prov_a", &a.uri()),
            Upstream::openai("m_b", "prov_b", &b.uri()),
        ],
        "chain",
        &["m_a", "m_b"],
        48,
    )
    .await;

    let d = complete(&router, "chain").await;
    assert!(
        d.meta.learned_capabilities.is_empty(),
        "an unresolvable rejection must not learn",
    );
    assert!(d.result.is_ok());

    let d2 = complete(&router, "chain").await;
    assert!(d2.meta.learned_capabilities.is_empty());
    assert_eq!(hits(&a).await, 2, "A re-dialed: nothing was learned");
}

/// A refusal text the lane does learn from on a 400: the client request that
/// draws it, and the one edit the learned fact makes.
struct Teaching {
    name: &'static str,
    request: fn() -> ChatRequest,
    refusal: fn() -> Refusal,
    edit: fn(&mut WireCall),
}

const TEACHINGS: [Teaching; 3] = [
    Teaching {
        name: "beta flag",
        request: || both_flags(NICKNAME),
        refusal: beta_refusal,
        edit: |call| call.beta = KEPT.to_string(),
    },
    Teaching {
        name: "output ceiling",
        request: || ChatRequest {
            max_tokens: Some(1_000_000),
            ..conversation(NICKNAME)
        },
        refusal: || {
            let (status, body) = capture(include_str!(
                "../fixtures/rejections/anthropic-api/max-tokens-above-model-limit-messages.json"
            ));
            Refusal {
                status,
                body,
                refuses: |call| call.body["max_tokens"] == json!(1_000_000),
            }
        },
        edit: |call| call.body["max_tokens"] = json!(128_000),
    },
    Teaching {
        name: "dropped field",
        request: || ChatRequest {
            temperature: Some(0.5),
            ..conversation(NICKNAME)
        },
        refusal: || Refusal {
            status: 400,
            body: json!({"type": "error", "error": {
                "type": "invalid_request_error",
                "message": "temperature: Extra inputs are not permitted",
            }})
            .to_string(),
            refuses: |call| call.body.get("temperature").is_some(),
        },
        edit: |call| {
            let body = call.body.as_object_mut().expect("an object body");
            body.remove("temperature");
        },
    },
];

#[tokio::test]
async fn a_perfect_refusal_text_teaches_only_on_a_request_fault_status() {
    for teaching in &TEACHINGS {
        for status in [400u16, 401, 403, 429, 500, 503, 529] {
            for surface in SURFACES {
                let row = format!("{} / {status} / {surface:?}", teaching.name);
                // Arrange
                let refusal = Refusal {
                    status,
                    ..(teaching.refusal)()
                };
                let refuses = refusal.refuses;
                let lane = Lane::start(refusal).await;

                // Act
                let (result, meta) = lane.send(surface, (teaching.request)()).await;

                // Assert
                let calls = lane.take_calls();
                let first = calls[0].clone();
                assert!(refuses(&first), "{row}: premise: the element is sent");
                let teaches = status == 400;
                assert_eq!(result.is_ok(), teaches, "{row}: {:?}", result.err());
                assert_eq!(
                    meta.learned_capabilities.len(),
                    usize::from(teaches),
                    "{row}: learn events"
                );
                let mut expected = first.clone();
                if teaches {
                    (teaching.edit)(&mut expected);
                }
                assert!(
                    calls[1..].iter().all(|call| *call == expected),
                    "{row}: {calls:?}"
                );

                // Act: the next request, on a healthy upstream.
                lane.stop_refusing();
                let (result, _) = lane.send(surface, (teaching.request)()).await;

                // Assert
                assert!(result.is_ok(), "{row}: {:?}", result.err());
                assert_eq!(lane.take_calls(), [expected], "{row}: the next request");
            }
        }
    }
}
