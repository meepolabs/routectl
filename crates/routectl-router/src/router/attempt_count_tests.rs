//! Which provider calls `DispatchMeta::attempt_count` counts, by the error a
//! call returned, and that the walk's own per-target counter still counts the
//! ones it leaves out.

use std::collections::BTreeMap;
use std::sync::Arc;

use routectl_core::{
    ChatRequest, EligibilityReason, Error, RefusalReason, ReplyDefect, Result, UpstreamReason,
};
use routectl_testkit::with_capture;

use super::super::Router;
use super::super::scripted_provider_test_support::ScriptedProvider;
use super::RouterOptions;
use crate::config::{AliasValue, Config, ProviderEntry};
use crate::resolved::ResolvedModel;

const ALIAS: &str = "a";
const NICKNAME: &str = "m";

/// A one-target router whose provider answers `answer`.
fn router(answer: fn(&ChatRequest) -> Result<()>) -> Router {
    let mut config = Config::default();
    config.retry.max_attempts = 1;
    config
        .providers
        .insert("p".into(), ProviderEntry::anthropic_api("literal:k"));
    config
        .aliases
        .insert(ALIAS.into(), AliasValue::Single(NICKNAME.into()));
    let model = ResolvedModel::new(NICKNAME, "p", ScriptedProvider::new(None, answer), "up");
    let mut router = Router::new(Arc::new(config));
    router.install_resolved_models(BTreeMap::from([(NICKNAME.to_string(), Arc::new(model))]));
    router
}

fn request() -> ChatRequest {
    ChatRequest {
        model: ALIAS.into(),
        ..Default::default()
    }
}

#[test]
fn a_call_counts_by_what_its_error_says_about_the_send() {
    type Row = (&'static str, u32, fn() -> Error);
    let rows: [Row; 23] = [
        ("an error status", 1, || Error::upstream("p", 500, "down")),
        ("a failed connection", 1, || {
            Error::unreachable("p", "refused")
        }),
        ("a deadline", 1, || Error::attempt_deadline("p", "late")),
        ("a cut stream", 1, || Error::upstream_cut("p", "cut")),
        ("a refused reply", 1, || {
            Error::upstream_rejected("p", "odd", ReplyDefect::whole("odd"))
        }),
        ("a reply that does not convert", 1, || {
            Error::normalize_response("p", "odd")
        }),
        ("a stream that does not read", 1, || Error::streaming("odd")),
        ("a request that does not convert", 0, || {
            Error::normalize_request("p", "odd", RefusalReason::Unrepresentable)
        }),
        ("a broken request rule", 0, || {
            Error::Validation("odd".into(), RefusalReason::CacheBreakpointCap)
        }),
        ("a local refusal", 0, || Error::LocalRefusal {
            provider: "p".into(),
            detail: "odd".into(),
            reason: RefusalReason::Unrepresentable,
        }),
        ("a credential that cannot be read", 0, || {
            Error::Auth("gone".into())
        }),
        ("a stored login that cannot be used", 0, || {
            Error::StoredLogin("gone".into())
        }),
        ("a refused refresh token", 0, || Error::Credential {
            detail: "gone".into(),
            reason: UpstreamReason::CredentialInvalid,
            parked_until_ms: None,
        }),
        ("a configuration error", 0, || Error::Config("odd".into())),
        ("a request that does not build", 0, || {
            Error::Internal("odd".into())
        }),
        ("no token counting", 0, || {
            Error::NotImplemented("p".into(), "count_tokens".into())
        }),
        ("no usable credential", 0, || Error::LocallyUnavailable {
            reason: EligibilityReason::CredentialUnusable,
            retry_after: None,
            stored_login: true,
        }),
        ("no lane with the capability", 0, || {
            Error::capability_unsupported_everywhere("web_search", Vec::<String>::new())
        }),
        ("an unknown provider", 0, || {
            Error::UnknownProvider("p".into())
        }),
        ("an unknown alias", 0, || Error::UnknownAlias("a".into())),
        ("a model that failed to load", 0, || {
            Error::ModelNotLoaded("m".into())
        }),
        ("a local file error", 0, || {
            Error::Io(std::io::Error::other("odd"))
        }),
        ("a local JSON error", 0, || {
            Error::Json(serde_json::from_str::<u8>("{").expect_err("not a number"))
        }),
    ];
    let got = rows.map(|(name, _, error)| (name, u32::from(super::was_sent(&error()))));
    assert_eq!(got, rows.map(|(name, expected, _)| (name, expected)));
}

#[tokio::test]
async fn a_refused_call_is_not_an_upstream_attempt_but_stays_an_attempt_on_its_target() {
    fn refuses(_: &ChatRequest) -> Result<()> {
        Err(Error::LocalRefusal {
            provider: "p".into(),
            detail: "odd".into(),
            reason: RefusalReason::Unrepresentable,
        })
    }
    let router = router(refuses);

    let (dispatched, events) = with_capture(Box::pin(
        router.complete_with_options(request(), RouterOptions::new()),
    ))
    .await;

    assert!(dispatched.result.is_err());
    assert_eq!(dispatched.meta.attempt_count, 0);
    let decision = events
        .iter()
        .find(|e| e.message == "retry decision")
        .expect("the walk decides on the failure");
    assert_eq!(decision.field("attempt"), Some("1"));
}
