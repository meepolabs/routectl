//! The token-estimate calibration numerator is stamped for EVERY dispatched
//! attempt, not only the ones the trim advisories select for.
//!
//! `record_would_trim` returns early for a request below
//! `trigger_tokens`, leaving every `would_trim_*` field `None`. The
//! calibration estimate must survive that early return: gating the evidence
//! on request size would train a per-lane correction factor exclusively on
//! large requests, which is exactly the population bias that makes a learned
//! factor untrustworthy on the ordinary traffic it would then be applied to.
//!
//! The dispatch-level tests below hold the stamp to the request the provider
//! was handed, so they pin what is stamped and not which function stamps it.
use super::auto_emit_cache_control_tests::{
    CapturingProvider, anthropic_entry, blocks_system_req, front_marker, rig,
};
use super::context_reduction_dispatch_tests::{
    anthropic_entry_reduction_off, first_tool_result_content, req_with_pretty_tool_result,
};
use super::*;
use crate::config::ProviderEntry;
use crate::token_estimate::estimate_total_tokens;
use parking_lot::Mutex;
use routectl_core::schema::{Message, MessageContent, Role};
use routectl_core::{CacheControl, ContentPart, KnownContentPart};
use std::sync::atomic::AtomicUsize;

const PROVIDER_KIND: &str = "anthropic-api";
const SERVED_MODEL: &str = "pt-opus-4-8";
const UPSTREAM: &str = "claude-opus-4-8";

/// A one-turn request far below any plausible trim trigger.
fn tiny_req() -> ChatRequest {
    ChatRequest {
        model: UPSTREAM.into(),
        messages: vec![Message {
            refusal: None,
            role: Role::User,
            content: MessageContent::Text("hi".into()),
            reasoning: None,
            reasoning_details: vec![],
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extras: serde_json::Map::new(),
        }]
        .into(),
        ..Default::default()
    }
}

#[test]
fn calibration_estimate_is_stamped_below_the_trim_trigger() {
    // Arrange: a request so small that every would-trim advisory declines.
    let router = Router::new(Arc::new(Config::default()));
    let req = tiny_req();
    let mut meta = DispatchMeta::for_alias(SERVED_MODEL);

    // Act
    router.record_would_trim(&req, Some(PROVIDER_KIND), SERVED_MODEL, None, &mut meta);

    // Assert: the trim advisories all declined (proving the early return was
    // taken) while the calibration estimate still landed, carrying exactly
    // the estimator's value for the dispatched payload.
    assert_eq!(
        meta.would_trim_recorder_version, None,
        "sanity: this request is below the trim trigger",
    );
    assert_eq!(meta.would_trim_tokens, None);
    assert_eq!(
        meta.calib_estimated_tokens,
        Some(crate::token_estimate::estimate_total_tokens(&req)),
        "the calibration estimate must survive the trim-trigger early return",
    );
}

#[test]
fn calibration_estimate_is_the_last_dispatched_attempts_estimate() {
    // Arrange: two successive attempts against the same meta, the second
    // carrying a materially larger payload -- the shape a chain walk that
    // falls forward produces.
    let router = Router::new(Arc::new(Config::default()));
    let mut meta = DispatchMeta::for_alias(SERVED_MODEL);
    let first = tiny_req();
    let mut second = tiny_req();
    second.messages = vec![Message {
        refusal: None,
        role: Role::User,
        content: MessageContent::Text("x".repeat(4_000)),
        reasoning: None,
        reasoning_details: vec![],
        name: None,
        tool_call_id: None,
        tool_calls: None,
        extras: serde_json::Map::new(),
    }]
    .into();

    // Act
    for req in [&first, &second] {
        router.record_would_trim(req, Some(PROVIDER_KIND), SERVED_MODEL, None, &mut meta);
    }

    // Assert: last-writer-wins, so the value describes the attempt whose
    // reported usage will be the paired actual -- not the first attempt's.
    assert_eq!(
        meta.calib_estimated_tokens,
        Some(crate::token_estimate::estimate_total_tokens(&second)),
    );
    assert_ne!(
        meta.calib_estimated_tokens,
        Some(crate::token_estimate::estimate_total_tokens(&first)),
        "sanity: the two payloads must estimate differently",
    );
}

/// The stamp must not depend on request size, so requests on both sides of
/// this estimate are dispatched.
const LARGE_REQUEST_TOKENS: u64 = 100_000;

type Captured = Arc<Mutex<Vec<ChatRequest>>>;

#[derive(Clone, Copy, Debug)]
enum Delivery {
    Complete,
    Stream,
}

const DELIVERIES: [Delivery; 2] = [Delivery::Complete, Delivery::Stream];

/// Dispatch `req` through the public entry point and return the metadata of
/// the served request.
async fn dispatch_served(router: &Router, delivery: Delivery, req: ChatRequest) -> DispatchMeta {
    let options = RouterOptions::default();
    match delivery {
        Delivery::Complete => {
            let dispatched = router.complete_with_options(req, options).await;
            dispatched.result.expect("the completion is served");
            dispatched.meta
        }
        Delivery::Stream => {
            let dispatched = router.stream_with_options(req, options).await;
            assert!(dispatched.result.is_ok(), "the stream is served");
            dispatched.meta
        }
    }
}

fn user_text_req(model: &str, text: String) -> ChatRequest {
    let mut req = tiny_req();
    req.model = model.into();
    Arc::make_mut(&mut req.messages)[0].content = MessageContent::Text(text);
    req
}

/// The indented tool result the shaping tests send, and its minified form.
/// Two hundred rows, so minifying moves the estimate by hundreds of tokens.
fn tool_result_json() -> (String, String) {
    let rows = serde_json::json!({ "rows": (0..200).collect::<Vec<u32>>() });
    (
        serde_json::to_string_pretty(&rows).expect("indented json"),
        rows.to_string(),
    )
}

/// A request dispatch both minifies (an indented JSON tool result) and marks
/// (system blocks for the front marker, no caller breakpoint anywhere).
fn shapeable_req(model: &str) -> ChatRequest {
    let mut req = req_with_pretty_tool_result();
    req.model = model.into();
    req.system = blocks_system_req().system;
    let MessageContent::Parts(parts) = &mut Arc::make_mut(&mut req.messages)[1].content else {
        panic!("expected parts");
    };
    let ContentPart::Known(KnownContentPart::ToolResult { content, .. }) = &mut parts[0] else {
        panic!("expected a tool result");
    };
    *content = serde_json::json!(tool_result_json().0);
    req
}

/// Alias `alias` over two targets: the first answers every attempt with a 503
/// and the second serves. One attempt per target.
fn fallback_router(first: ProviderEntry, second: ProviderEntry) -> (Router, Captured, Captured) {
    let mut config = Config {
        retry: RetryPolicy {
            max_attempts: 1,
            initial_backoff_ms: 0,
            ..Default::default()
        },
        ..Config::default()
    };
    config.aliases.insert(
        "alias".into(),
        AliasValue::Chain(vec!["m-first".into(), "m-second".into()]),
    );
    let mut models = BTreeMap::new();
    let mut add_target = |name: &str, entry: ProviderEntry, fail_first: usize| {
        let captured = Captured::default();
        let provider: Arc<dyn Provider> = Arc::new(CapturingProvider {
            id: name.into(),
            captured: captured.clone(),
            fail_first,
            seen: AtomicUsize::new(0),
        });
        let (nickname, provider_name) = (format!("m-{name}"), format!("p-{name}"));
        config.providers.insert(provider_name.clone(), entry);
        models.insert(
            nickname.clone(),
            Arc::new(ResolvedModel::new(
                nickname,
                provider_name,
                provider,
                "upstream-model",
            )),
        );
        captured
    };
    let first_seen = add_target("first", first, usize::MAX);
    let second_seen = add_target("second", second, 0);
    let mut router = Router::new(Arc::new(config));
    router.install_resolved_models(models);
    (router, first_seen, second_seen)
}

#[tokio::test]
async fn dispatch_stamps_the_estimate_of_the_received_body_at_any_size() {
    for (size, text, is_large) in [
        ("small", "hi".to_owned(), false),
        ("large", "x".repeat(500_000), true),
    ] {
        for delivery in DELIVERIES {
            // Arrange
            let (router, captured) = rig(anthropic_entry(), true, 0);

            // Act
            let meta = dispatch_served(&router, delivery, user_text_req("m", text.clone())).await;

            // Assert
            let captured = captured.lock();
            assert_eq!(captured.len(), 1, "{size} {delivery:?}: one dispatch");
            let received = estimate_total_tokens(&captured[0]);
            assert_eq!(
                received > LARGE_REQUEST_TOKENS,
                is_large,
                "{size} {delivery:?}: sanity: the fixture estimates at {received}",
            );
            assert_eq!(
                meta.calib_estimated_tokens,
                Some(received),
                "{size} {delivery:?}: the stamp must describe the received body",
            );
        }
    }
}

#[tokio::test]
async fn dispatch_stamps_the_body_as_minified_and_marked() {
    for delivery in DELIVERIES {
        // Arrange
        let (router, captured) = rig(anthropic_entry(), true, 0);
        let inbound = shapeable_req("m");

        // Act
        let meta = dispatch_served(&router, delivery, inbound.clone()).await;

        // Assert: dispatch really minified the tool result and placed both
        // markers, so the received body is not the inbound one.
        let captured = captured.lock();
        let received = captured.first().expect("one dispatch");
        assert_eq!(
            first_tool_result_content(received),
            &serde_json::json!(tool_result_json().1),
            "{delivery:?}: sanity: the tool result was minified",
        );
        assert_eq!(
            received.cache_control,
            Some(CacheControl::ephemeral_5m()),
            "{delivery:?}: sanity: the terminal marker was placed",
        );
        assert_eq!(
            front_marker(received),
            Some(CacheControl::ephemeral_5m()),
            "{delivery:?}: sanity: the front marker was placed",
        );
        assert_eq!(
            meta.calib_estimated_tokens,
            Some(estimate_total_tokens(received)),
            "{delivery:?}: the stamp must describe the shaped body",
        );
        assert_ne!(
            meta.calib_estimated_tokens,
            Some(estimate_total_tokens(&inbound)),
            "{delivery:?}: the stamp must not describe the inbound body",
        );
    }
}

#[tokio::test]
async fn fallback_stamps_each_target_once_and_keeps_the_served_targets_estimate() {
    for delivery in DELIVERIES {
        // Arrange: only the second target minifies, so the bodies differ.
        let (router, first, second) =
            fallback_router(anthropic_entry_reduction_off(), anthropic_entry());
        take_calibration_stamps();

        // Act
        let meta = dispatch_served(&router, delivery, shapeable_req("alias")).await;

        // Assert
        let stamps = take_calibration_stamps();
        let (first, second) = (first.lock(), second.lock());
        assert_eq!(
            (first.len(), second.len()),
            (1, 1),
            "{delivery:?}: sanity: each target was dialed once",
        );
        let served = estimate_total_tokens(&second[0]);
        assert_ne!(
            estimate_total_tokens(&first[0]),
            served,
            "{delivery:?}: sanity: the two bodies must estimate differently",
        );
        assert_eq!(
            meta.calib_estimated_tokens,
            Some(served),
            "{delivery:?}: the stamp must describe the target that served",
        );
        assert_eq!(stamps, 2, "{delivery:?}: one stamp per target");
    }
}

#[tokio::test]
async fn retrying_a_target_does_not_stamp_it_again() {
    // Arrange: two 503s, then success, all on one target. Nothing repairs the
    // request between attempts, so no re-stamp is due.
    let (router, captured) = rig(anthropic_entry(), true, 2);
    take_calibration_stamps();

    // Act
    let meta = dispatch_served(&router, Delivery::Complete, shapeable_req("m")).await;

    // Assert
    let stamps = take_calibration_stamps();
    let captured = captured.lock();
    assert_eq!(captured.len(), 3, "sanity: the target was retried twice");
    assert_eq!(
        meta.calib_estimated_tokens,
        Some(estimate_total_tokens(&captured[2])),
        "the one stamp must describe the attempt that served",
    );
    assert_eq!(stamps, 1, "one stamp per target, not one per attempt");
}
