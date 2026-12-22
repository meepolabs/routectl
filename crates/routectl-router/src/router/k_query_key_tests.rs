//! The K sample write is keyed by the served model nickname
//! (`meta.served_model`), never by the upstream wire id.
use super::*;
use std::time::SystemTime;

const SESSION: &str = "sess-k-regression";
const PROVIDER_KIND: &str = "anthropic-api";
/// Served model nickname -- the label `record_k_sample` writes under.
const SERVED_MODEL: &str = "pt-opus-4-8";
/// Upstream wire id, distinct from the nickname.
const UPSTREAM: &str = "claude-opus-4-8";

fn key(model: &str) -> crate::k_estimator::KSessionKey {
    crate::k_estimator::KSessionKey {
        session_key: SESSION.into(),
        provider_kind: PROVIDER_KIND.into(),
        model: model.into(),
    }
}

#[test]
fn the_store_key_is_the_served_model_triple() {
    let store_key = super::k_query_key(Some(SESSION), Some(PROVIDER_KIND), SERVED_MODEL)
        .store_key()
        .expect("a keyed request has a store key");

    assert_eq!(store_key, key(SERVED_MODEL));
    assert_ne!(
        store_key,
        key(UPSTREAM),
        "the model dimension is the nickname, never the upstream wire id",
    );
}

#[test]
fn k_query_key_normalizes_absent_provider_kind_and_skips_keyless_writes() {
    let no_kind = super::k_query_key(Some(SESSION), None, SERVED_MODEL);
    assert_eq!(
        no_kind
            .store_key()
            .expect("a keyed request has a store key")
            .provider_kind,
        "",
    );

    let keyless = super::k_query_key(None, Some(PROVIDER_KIND), SERVED_MODEL);
    assert_eq!(
        keyless.store_key(),
        None,
        "a keyless request has no triple to accumulate against",
    );
}

#[test]
fn a_recorded_sample_lands_under_the_derived_store_key() {
    let router = Router::new(Arc::new(Config::default()));
    router.record_k_sample(
        Some(SESSION),
        PROVIDER_KIND,
        SERVED_MODEL,
        1,
        SystemTime::now(),
    );

    let derived = super::k_query_key(Some(SESSION), Some(PROVIDER_KIND), SERVED_MODEL);

    assert_eq!(
        router
            .k_session_store
            .get(&derived.store_key().expect("keyed"))
            .expect("the derived key addresses the recorded window")
            .len(),
        1,
    );
}
