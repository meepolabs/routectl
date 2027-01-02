//! Structured-log safety for the forwarded-mode (pure-proxy) INGRESS
//! admission rejections.
//!
//! When `ingress_handle` rejects a forwarded request at admission it emits
//! ONE WARN. This test pins the operator-grep contract: the WARN carries
//! SAFE dimensions only (`reason`, `status`, `credential_source`,
//! `has_client_session_id`) and NEVER the forwarded token -- in a field, in
//! the message, or anywhere.
//!
//! Lives in its own integration-test binary (not the CLI lib's unit tests)
//! on purpose: a thread-local capture subscriber over a shared `warn!`
//! callsite is unreliable inside the 600+-test lib binary, because sibling
//! tests hit the same callsite under the default `NoSubscriber` first and
//! poison tracing's global per-callsite `Interest` cache. In a dedicated
//! binary the callsite is only ever evaluated under this capture subscriber.
//! Mirrors the router-side `forwarded_auth_terminal_log.rs` capture pattern.

use std::sync::Arc;

use arc_swap::ArcSwap;
use axum::http::{HeaderMap, HeaderName, HeaderValue, header::AUTHORIZATION};
use routectl_cli::handlers::ingress_handle::ingress_handle;
use routectl_cli::ingress::MitmSeamNonce;
use routectl_cli::ingress::anthropic::AnthropicIngress;
use routectl_cli::server::AppState;
use routectl_router::{ActivationState, Config, MitmConfig, Router};
use routectl_testkit::{CapturedEvent, with_capture};
use routectl_usage::test_support::start_writer;

/// The forwarded token. Distinctive so any leak into a log field, the log
/// message, or the client response is unmistakable.
const FORWARDED_TOKEN: &str = "sk-ant-oat01-FORWARDED-INGRESS-must-never-surface";

/// The MITM seam header the forwarded-mode admission gate treats as the hint
/// that a request arrived through the MITM proxy leg -- ONLY when its value
/// matches the `AppState`'s `MitmSeamNonce` (see `identity_missing_headers`).
const MITM_PROXIED_HEADER: &str = "x-routectl-mitm-proxied";

/// Build a forwarded-mode `AppState` (a present `[mitm]` block, transport
/// only -- forwardedness is a per-provider config choice now, not a
/// `[mitm]` one) with an isolated in-tempdir usage writer. `AppState::
/// for_test` is `#[cfg(test)]`-only (not visible to an integration crate),
/// so we build the pub-field struct directly.
fn forwarded_app_state() -> (Arc<AppState>, tempfile::TempDir) {
    let router = Router::new(Arc::new(Config {
        mitm: Some(MitmConfig::default()),
        ..Default::default()
    }));
    let dir = tempfile::tempdir().expect("usage tempdir");
    // enabled=false: the admission-rejection path never writes a usage row,
    // but the handle must be constructible. Drop the owning writer; the
    // handle stays usable (accepts-and-drops once the channel closes).
    let (usage, _writer) = start_writer(dir.path().join("usage.db"), 128, 0);
    let state = Arc::new(AppState {
        router: Arc::new(ArcSwap::from_pointee(router)),
        usage,
        activation: Arc::new(ArcSwap::from_pointee(ActivationState::default())),
        mitm_seam_nonce: Arc::new(MitmSeamNonce::generate()),
        cc_pin_drift: routectl_cli::server::cc_pin_drift::CcPinDriftGuard::new(),
        unread_cache_writes: std::sync::Arc::default(),
        problems: std::sync::Arc::default(),
        purge_settlements: std::sync::Arc::new(
            routectl_cli::server::purge_settlement::SettlementTracker::new().0,
        ),
        confirmation_advances: std::sync::Arc::new(
            routectl_cli::server::confirmation_advance::ConfirmationTracker::new(),
        ),
        context_anchors: std::sync::Arc::default(),
        conversation_key_salt: None,
        prices: std::sync::Arc::new(routectl_router::prices::PriceBook::new(
            dir.path().join("prices.json"),
        )),
    });
    (state, dir)
}

/// Headers for a MITM-marked forwarded request carrying the distinctive
/// bearer but NO `x-claude-code-session-id`: that is the `identity_missing`
/// case, which is the strongest leak probe because it carries a token.
/// Stamps `nonce`'s exact value -- a bare/wrong value would downgrade to
/// seam-absent and never reach the identity_missing rejection this test
/// exercises.
fn identity_missing_headers(nonce: &MitmSeamNonce) -> HeaderMap {
    let mut h = HeaderMap::new();
    h.insert(
        HeaderName::from_static(MITM_PROXIED_HEADER),
        nonce.header_value(),
    );
    h.insert(
        AUTHORIZATION,
        HeaderValue::from_str(&format!("Bearer {FORWARDED_TOKEN}")).unwrap(),
    );
    h
}

#[tokio::test]
async fn rejection_logs_safe_dimensions_and_never_the_token() {
    let (state, _dir) = forwarded_app_state();
    let headers = identity_missing_headers(&state.mitm_seam_nonce);
    // Admission runs before body parse, so the body is never inspected on
    // the rejection path.
    let body: std::result::Result<axum::body::Bytes, axum::extract::rejection::BytesRejection> =
        Ok(axum::body::Bytes::from_static(b"{}"));

    let (resp, events) = with_capture(Box::pin(ingress_handle(
        state,
        headers,
        None,
        body,
        AnthropicIngress,
    )))
    .await;

    // The request was rejected at admission (HTTP 400 identity_missing).
    assert_eq!(resp.status().as_u16(), 400);

    // Exactly one rejection WARN, carrying SAFE dimensions only.
    let rejections: Vec<&CapturedEvent> = events
        .iter()
        .filter(|e| {
            e.fields
                .iter()
                .any(|(k, v)| k == "reason" && v == "identity_missing")
        })
        .collect();
    assert_eq!(
        rejections.len(),
        1,
        "expected exactly one rejection WARN; got: {events:?}"
    );
    let rejection = rejections[0];
    assert_eq!(rejection.level, tracing::Level::WARN);

    assert_eq!(rejection.field("reason"), Some("identity_missing"));
    assert_eq!(rejection.field("status"), Some("400"));
    assert_eq!(rejection.field("credential_source"), Some("forwarded"));
    assert_eq!(
        rejection.field("has_client_session_id"),
        Some("false"),
        "the identity_missing case carries no client session id",
    );

    // The forwarded token must NOT appear in ANY captured event -- not in a
    // field value, not in the message.
    for e in &events {
        assert!(
            !e.message.contains(FORWARDED_TOKEN),
            "log message leaked the forwarded token: {}",
            e.message
        );
        for (k, v) in &e.fields {
            assert!(
                !v.contains(FORWARDED_TOKEN),
                "log field `{k}` leaked the forwarded token: {v}"
            );
        }
    }
}
