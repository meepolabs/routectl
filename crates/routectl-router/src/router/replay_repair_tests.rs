//! Integration coverage for the router reasoning-replay strip-repair arm:
//! the fixed correctness branch that turns a proven replay rejection into a
//! single stripped in-request retry, drives the two-phase learn (commit on a
//! stripped success, release on a repeat or unrelated failure), strips
//! proactively once a negative persists, and leaves an ordinary bad request
//! on the ordinary path.
//!
//! Each test drives a REAL `complete` dispatch through a mock provider that
//! answers the replay-rejection fixture on the carried variant and
//! succeeds on the stripped one, counting calls so the additive
//! (never multiplicative, never nested) call bound is asserted directly.

use super::super::Router;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use futures::stream::BoxStream;
use routectl_core::{
    CODEX_OAUTH, ChatChunk, ChatRequest, ChatResponse, Choice, Error, Message, MessageContent,
    OPENAI_RESPONSES_V1, Provider, ReasoningDetail, ReasoningDetailKind, Result, Role,
};
use serde_json::json;

use crate::config::{AliasValue, Config};
use crate::resolved::ResolvedModel;

/// The pinned replay-rejection body, byte-exact. The replay-fixture
/// corpus is gitignored and never ships, so this is an inline constant; it
/// carries no secret.
const REPLAY_REJECT_BODY: &str = r#"{"error":{"code":"validation_error","message":"encrypted content missing recognized prefix (expected `rsn_` or `smry_`)","param":null,"type":"invalid_request_error"}}"#;

/// The cross-account replay rejection as captured from the content-prefix
/// family, byte-exact: a blob with a recognized prefix minted under another
/// account.
const CROSS_ACCOUNT_REJECT_BODY: &str = r#"{"error":{"code":"validation_error","message":"encrypted reasoning was created for a different account or provider","param":null,"type":"invalid_request_error"}}"#;

/// The cross-account tokens around a message that only embeds the anchor,
/// so the anchor must hold at the start of the message to match.
const CROSS_ACCOUNT_NEAR_MISS_BODY: &str = r#"{"error":{"code":"validation_error","message":"the encrypted reasoning was created for a different account or provider","param":null,"type":"invalid_request_error"}}"#;

/// A generic 400 that is NOT a replay rejection: its tokens match no proven
/// signature, so the classifier keeps it a plain bad request.
const GENERIC_400_BODY: &str =
    r#"{"error":{"type":"invalid_request_error","message":"malformed request"}}"#;

/// A mock openai-responses backend whose lane is mantle. It answers the
/// replay rejection on any request that still carries a reasoning artifact
/// and succeeds once the artifacts are stripped, so a repair round trip is
/// exactly two counted provider calls. `always_reject` keeps rejecting even
/// the stripped variant (the repeat-rejection release path); `fixed_400`
/// answers its 400 regardless (the ordinary path). `reject_body` is the
/// rejection a carried artifact draws. Once `heal` is
/// set, upstream serves the CARRIED variant too (the fix that lets a lapsed
/// negative's re-probe succeed outright) -- the clear-on-success path.
struct ReplayMockProvider {
    calls: AtomicUsize,
    always_reject: bool,
    fixed_400: Option<&'static str>,
    reject_body: &'static str,
    healed: AtomicBool,
}

impl ReplayMockProvider {
    fn new() -> Self {
        Self {
            calls: AtomicUsize::new(0),
            always_reject: false,
            fixed_400: None,
            reject_body: REPLAY_REJECT_BODY,
            healed: AtomicBool::new(false),
        }
    }

    fn always_reject() -> Self {
        Self {
            always_reject: true,
            ..Self::new()
        }
    }

    fn generic_400() -> Self {
        Self::answering_400(GENERIC_400_BODY)
    }

    /// Answers `body` with a 400 on every request, carried or stripped.
    fn answering_400(body: &'static str) -> Self {
        Self {
            fixed_400: Some(body),
            ..Self::new()
        }
    }

    /// Rejects a carried artifact with `body` instead of the prefix
    /// rejection, and serves the stripped variant.
    fn rejecting_carried_with(body: &'static str) -> Self {
        Self {
            reject_body: body,
            ..Self::new()
        }
    }

    /// Upstream fixed the incompatibility: from now on the carried variant
    /// succeeds, so a lapsed negative's admitted re-probe passes outright.
    fn heal(&self) {
        self.healed.store(true, Ordering::SeqCst);
    }
}

#[async_trait::async_trait]
impl Provider for ReplayMockProvider {
    fn id(&self) -> &'static str {
        "replay-mock"
    }
    fn normalize_request(&self, _: &ChatRequest) -> Result<serde_json::Value> {
        Ok(json!({}))
    }
    fn normalize_response(&self, _: serde_json::Value) -> Result<ChatResponse> {
        Err(Error::normalize_response("replay-mock", "unused"))
    }
    fn replay_lane(&self) -> routectl_core::ReplayScheme {
        routectl_core::ReplayScheme::Mantle
    }
    async fn complete(&self, req: ChatRequest) -> Result<ChatResponse> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if let Some(body) = self.fixed_400 {
            return Err(Error::upstream("replay-mock", 400, body));
        }
        if self.healed.load(Ordering::SeqCst) {
            return Ok(success_response());
        }
        let carries_artifact = req
            .messages
            .iter()
            .any(|message| !message.reasoning_details.is_empty());
        if self.always_reject || carries_artifact {
            return Err(Error::upstream("replay-mock", 400, self.reject_body));
        }
        Ok(success_response())
    }
    async fn stream(&self, _: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        Err(Error::upstream("replay-mock", 500, "unused"))
    }
}

fn success_response() -> ChatResponse {
    ChatResponse {
        choices: vec![Choice {
            index: 0,
            message: Message {
                role: Role::Assistant,
                content: MessageContent::Text("ok".into()),
                reasoning: None,
                reasoning_details: vec![],
                name: None,
                tool_call_id: None,
                tool_calls: None,
                refusal: None,
                extras: serde_json::Map::new(),
            },
            finish_reason: Some("stop".into()),
            matched_stop_sequence: None,
            logprobs: None,
        }],
        ..Default::default()
    }
}

/// An assistant turn echoing one reasoning artifact of the given format tag.
fn assistant_with_artifact(format: &str) -> Message {
    Message {
        role: Role::Assistant,
        content: MessageContent::Text("prior answer".into()),
        reasoning: None,
        reasoning_details: vec![ReasoningDetail {
            kind: ReasoningDetailKind::Encrypted,
            id: Some("rs_1".into()),
            format: Some(format.to_string()),
            index: None,
            payload: json!({"encrypted_content": "opaque"}),
        }],
        name: None,
        tool_call_id: None,
        tool_calls: None,
        refusal: None,
        extras: serde_json::Map::new(),
    }
}

fn req_carrying(format: &str) -> ChatRequest {
    ChatRequest {
        model: "m1".into(),
        messages: vec![assistant_with_artifact(format)].into(),
        ..Default::default()
    }
}

/// Single openai-responses target `p1`/`m1`, the lane the mock declares
/// mantle. `openai-responses` is the fixture-backed kind the replay
/// classifier gates on.
const SINGLE_TARGET_TOML: &str = r#"
[providers.p1]
format = "openai-responses"
base_url = "https://api.openai.com/v1"
credential = "literal:k"
auth = "bearer"
"#;

/// Single openai-responses target `p1`/`m1` with a zero-hour decay window, so
/// a committed negative lapses immediately and its next carry is admitted as a
/// re-probe -- the arrangement the clear-on-success path settles.
const SINGLE_TARGET_ZERO_DECAY_TOML: &str = r#"
[capability]
decay_hours = 0

[providers.p1]
format = "openai-responses"
base_url = "https://api.openai.com/v1"
credential = "literal:k"
auth = "bearer"
"#;

/// Parse `toml_text` and install `provider` under nickname `m1` on provider
/// `p1`, mirroring the shared single-leg fixture.
fn router_from_toml(toml_text: &str, provider: Arc<dyn Provider>) -> Router {
    let config: Config = toml::from_str(toml_text).expect("valid test toml");
    let mut router = Router::new(Arc::new(config));
    let mut models: BTreeMap<String, Arc<ResolvedModel>> = BTreeMap::new();
    models.insert(
        "m1".to_string(),
        Arc::new(ResolvedModel::new("m1", "p1", provider, "wire-model")),
    );
    router.install_resolved_models(models);
    router
}

/// A two-entry fallback chain `m1 -> m2`, each on its own openai-responses
/// provider instance so per-target call counts are independent.
fn router_two_target_chain(p1: Arc<dyn Provider>, p2: Arc<dyn Provider>) -> Router {
    let toml_text = r#"
[providers.p1]
format = "openai-responses"
base_url = "https://api.openai.com/v1"
credential = "literal:k"
auth = "bearer"

[providers.p2]
format = "openai-responses"
base_url = "https://api.openai.com/v1"
credential = "literal:k"
auth = "bearer"
"#;
    let mut config: Config = toml::from_str(toml_text).expect("valid test toml");
    config.aliases.insert(
        "chain".into(),
        AliasValue::Chain(vec!["m1".into(), "m2".into()]),
    );
    let mut router = Router::new(Arc::new(config));
    let mut models: BTreeMap<String, Arc<ResolvedModel>> = BTreeMap::new();
    models.insert(
        "m1".into(),
        Arc::new(ResolvedModel::new("m1", "p1", p1, "wire-1")),
    );
    models.insert(
        "m2".into(),
        Arc::new(ResolvedModel::new("m2", "p2", p2, "wire-2")),
    );
    router.install_resolved_models(models);
    router
}

fn req_chain_carrying(format: &str) -> ChatRequest {
    ChatRequest {
        model: "chain".into(),
        messages: vec![assistant_with_artifact(format)].into(),
        ..Default::default()
    }
}

#[tokio::test]
async fn a_lapsed_carry_succeeding_outright_clears_the_negative_through_dispatch() {
    use super::super::RouterOptions;

    // Arrange -- a first request commits the negative; the zero-hour decay
    // window lapses it at once, so its next carry is admitted as a re-probe.
    let provider = Arc::new(ReplayMockProvider::new());
    let router = router_from_toml(SINGLE_TARGET_ZERO_DECAY_TOML, provider.clone());
    let first = router.complete(req_carrying(CODEX_OAUTH)).await;
    assert!(first.is_ok(), "the stripped repair commits the negative");
    assert_eq!(
        provider.calls.load(Ordering::SeqCst),
        2,
        "carried attempt rejected, stripped repair succeeded",
    );
    assert!(
        !router.learned_capability_snapshot().is_empty(),
        "the commit persisted a learned negative",
    );

    // Act -- upstream is fixed, so the admitted re-probe carries its artifact
    // and succeeds OUTRIGHT (no stripped repair).
    provider.heal();
    let dispatched = router
        .complete_with_options(req_carrying(CODEX_OAUTH), RouterOptions::default())
        .await;

    // Assert -- the carried variant succeeded on its first call (no repair),
    // the resident negative was cleared, and the clear rode out on the meta so
    // a warm rebuild cannot resurrect it.
    assert!(dispatched.result.is_ok(), "the carried variant succeeded");
    assert_eq!(
        provider.calls.load(Ordering::SeqCst),
        3,
        "the re-probe succeeded outright -- one carried call, no repair",
    );
    assert!(
        router.learned_capability_snapshot().is_empty(),
        "a successful carry clears the lapsed negative from the registry",
    );
    assert_eq!(
        dispatched.meta.cleared_capabilities.len(),
        1,
        "the clear rides out as one cleared-capability event on the meta",
    );
}

#[tokio::test]
async fn codex_blob_toward_mantle_repairs_in_exactly_two_calls() {
    // Arrange -- a codex artifact carried toward the mantle lane.
    let provider = Arc::new(ReplayMockProvider::new());
    let router = router_from_toml(SINGLE_TARGET_TOML, provider.clone());

    // Act
    let result = router.complete(req_carrying(CODEX_OAUTH)).await;

    // Assert -- carried variant rejected, stripped variant succeeded:
    // exactly two provider calls, and the negative was persisted.
    assert!(result.is_ok(), "the stripped repair must succeed");
    assert_eq!(
        provider.calls.load(Ordering::SeqCst),
        2,
        "one carried attempt plus one stripped repair",
    );
    assert!(
        !router.learned_capability_snapshot().is_empty(),
        "a stripped success commits the learned negative",
    );
}

#[tokio::test]
async fn repair_fires_once_per_target_and_never_nests_across_fallback() {
    // Arrange -- both targets reject even the stripped variant, so the
    // repair cannot succeed and the chain is walked. A nested or stacked
    // repair would multiply the per-target call count.
    let p1 = Arc::new(ReplayMockProvider::always_reject());
    let p2 = Arc::new(ReplayMockProvider::always_reject());
    let router = router_two_target_chain(
        p1.clone() as Arc<dyn Provider>,
        p2.clone() as Arc<dyn Provider>,
    );

    // Act
    let result = router.complete(req_chain_carrying(CODEX_OAUTH)).await;

    // Assert -- each target: one carried attempt + exactly one repair =
    // two calls, additive and not multiplied by any retry, then fallback.
    assert!(
        result.is_err(),
        "no target could serve the stripped variant"
    );
    assert_eq!(
        p1.calls.load(Ordering::SeqCst),
        2,
        "first target: carried + one repair, never nested",
    );
    assert_eq!(
        p2.calls.load(Ordering::SeqCst),
        2,
        "second target repairs independently, additive across the hop",
    );
    // Repeated rejection releases the provisional state: nothing persisted.
    assert!(
        router.learned_capability_snapshot().is_empty(),
        "a repair that hit the same rejection persists no negative",
    );
}

#[tokio::test]
async fn unrelated_failure_during_carry_releases_without_negative() {
    // Arrange -- the carried variant draws a generic 400 (not a replay
    // rejection). The repair branch is never entered; the provisional
    // state is released.
    let provider = Arc::new(ReplayMockProvider::generic_400());
    let router = router_from_toml(SINGLE_TARGET_TOML, provider.clone());

    // Act
    let result = router.complete(req_carrying(CODEX_OAUTH)).await;

    // Assert -- one call (ordinary bad-request path), no repair, no
    // persisted negative.
    assert!(result.is_err());
    assert_eq!(
        provider.calls.load(Ordering::SeqCst),
        1,
        "a generic 400 takes the ordinary path -- no stripped repair",
    );
    assert!(
        router.learned_capability_snapshot().is_empty(),
        "an unrelated failure learns nothing",
    );
}

#[tokio::test]
async fn generic_400_is_not_classified_as_a_replay_rejection() {
    // A generic 400 must not enter the repair arm even though the request
    // carried an artifact: proven by the single call and the untouched
    // learned registry (covered together with the release path above, but
    // pinned here as its own behavior).
    let provider = Arc::new(ReplayMockProvider::generic_400());
    let router = router_from_toml(SINGLE_TARGET_TOML, provider.clone());

    let result = router.complete(req_carrying(CODEX_OAUTH)).await;

    assert!(result.is_err());
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn persisted_negative_strips_proactively_with_no_carried_attempt() {
    // Arrange -- first request repairs and commits the negative.
    let provider = Arc::new(ReplayMockProvider::new());
    let router = router_from_toml(SINGLE_TARGET_TOML, provider.clone());
    let first = router.complete(req_carrying(CODEX_OAUTH)).await;
    assert!(first.is_ok());
    assert_eq!(provider.calls.load(Ordering::SeqCst), 2);

    // Act -- a later request on the same (scheme, target_lane).
    let second = router.complete(req_carrying(CODEX_OAUTH)).await;

    // Assert -- the acting negative forces a proactive strip: the stripped
    // variant is dispatched directly, so only ONE additional call fires and
    // there is no carried attempt.
    assert!(second.is_ok(), "the proactively stripped request succeeds");
    assert_eq!(
        provider.calls.load(Ordering::SeqCst),
        3,
        "the second request strips proactively -- one call, no carry",
    );
}

/// Three nicknames on one provider entry: `m1` and `m2` share the upstream
/// `wire-model`, `m3` sends `wire-other`. Each has its own mock so per-lane
/// call counts are independent.
fn router_sharing_one_provider(
    m1: Arc<dyn Provider>,
    m2: Arc<dyn Provider>,
    m3: Arc<dyn Provider>,
) -> Router {
    let config: Config = toml::from_str(SINGLE_TARGET_TOML).expect("valid test toml");
    let mut router = Router::new(Arc::new(config));
    let mut models: BTreeMap<String, Arc<ResolvedModel>> = BTreeMap::new();
    for (nickname, provider, upstream) in [
        ("m1", m1, "wire-model"),
        ("m2", m2, "wire-model"),
        ("m3", m3, "wire-other"),
    ] {
        models.insert(
            nickname.to_string(),
            Arc::new(ResolvedModel::new(nickname, "p1", provider, upstream)),
        );
    }
    router.install_resolved_models(models);
    router
}

fn req_for(model: &str, format: &str) -> ChatRequest {
    ChatRequest {
        model: model.into(),
        messages: vec![assistant_with_artifact(format)].into(),
        ..Default::default()
    }
}

#[tokio::test]
async fn a_replay_negative_is_shared_by_nicknames_on_one_upstream_and_no_other() {
    // Arrange -- `m1` learns the negative through a stripped repair.
    let m1 = Arc::new(ReplayMockProvider::new());
    let m2 = Arc::new(ReplayMockProvider::new());
    let m3 = Arc::new(ReplayMockProvider::new());
    let router = router_sharing_one_provider(
        m1.clone() as Arc<dyn Provider>,
        m2.clone() as Arc<dyn Provider>,
        m3.clone() as Arc<dyn Provider>,
    );
    let learned = router.complete(req_for("m1", CODEX_OAUTH)).await;
    assert!(learned.is_ok(), "the stripped repair commits the negative");
    assert_eq!(m1.calls.load(Ordering::SeqCst), 2);

    // Act
    let same_upstream = router.complete(req_for("m2", CODEX_OAUTH)).await;
    let other_upstream = router.complete(req_for("m3", CODEX_OAUTH)).await;

    // Assert -- `m2` reads the negative `m1` learned and strips proactively:
    // one call, no carried attempt. `m3` is the same provider entry on a
    // different upstream, so it is a different lane and carries again.
    assert!(same_upstream.is_ok());
    assert_eq!(
        m2.calls.load(Ordering::SeqCst),
        1,
        "a second nickname on the learned lane strips without a carry",
    );
    assert!(other_upstream.is_ok());
    assert_eq!(
        m3.calls.load(Ordering::SeqCst),
        2,
        "another upstream on the same provider entry learns for itself",
    );
}

#[tokio::test]
async fn ambiguous_tag_toward_mantle_is_stripped_by_the_ladder() {
    // SECURITY: an artifact whose ambiguous compatibility tag claims nothing
    // provable about the mantle lane is treated as non-portable by the
    // deterministic ladder (never by any tag-borne claim) -- so the repair
    // strips it and the request still succeeds.
    let provider = Arc::new(ReplayMockProvider::new());
    let router = router_from_toml(SINGLE_TARGET_TOML, provider.clone());

    let result = router.complete(req_carrying(OPENAI_RESPONSES_V1)).await;

    assert!(result.is_ok(), "the ladder strips the ambiguous artifact");
    assert_eq!(
        provider.calls.load(Ordering::SeqCst),
        2,
        "carried attempt rejected, stripped repair succeeded",
    );
}

/// A mantle-lane backend that rejects the carried variant and serves the
/// stripped one, advancing the shared capability registry's generation as it
/// serves: a reload landing after the carry was admitted and before its
/// settlement.
struct ReloadDuringRepairProvider {
    inner: ReplayMockProvider,
    registry: std::sync::OnceLock<Arc<crate::learned_capability::LearnedCapabilityRegistry>>,
}

#[async_trait::async_trait]
impl Provider for ReloadDuringRepairProvider {
    fn id(&self) -> &'static str {
        "replay-mock"
    }
    fn normalize_request(&self, req: &ChatRequest) -> Result<serde_json::Value> {
        self.inner.normalize_request(req)
    }
    fn normalize_response(&self, raw: serde_json::Value) -> Result<ChatResponse> {
        self.inner.normalize_response(raw)
    }
    fn replay_lane(&self) -> routectl_core::ReplayScheme {
        self.inner.replay_lane()
    }
    async fn complete(&self, req: ChatRequest) -> Result<ChatResponse> {
        let result = self.inner.complete(req).await;
        if result.is_ok() {
            self.registry
                .get()
                .expect("registry installed before dispatch")
                .advance_generation();
        }
        result
    }
    async fn stream(&self, req: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        self.inner.stream(req).await
    }
}

async fn dispatch_one_repair(router: &Router) -> super::super::Dispatched {
    router
        .complete_with_options(
            req_carrying(CODEX_OAUTH),
            super::super::RouterOptions::default(),
        )
        .await
}

#[tokio::test]
async fn a_repair_committed_across_a_generation_change_is_learned() {
    // Arrange -- the generation advances while the stripped repair is in
    // flight.
    let provider = Arc::new(ReloadDuringRepairProvider {
        inner: ReplayMockProvider::new(),
        registry: std::sync::OnceLock::new(),
    });
    let router = router_from_toml(SINGLE_TARGET_TOML, provider.clone());
    let generation_before = router.learned_capabilities.generation();
    provider
        .registry
        .set(Arc::clone(&router.learned_capabilities))
        .expect("registry installed once");

    // Act
    let dispatched = dispatch_one_repair(&router).await;

    // Assert -- the commit is not refused: the negative persists and the
    // record reports it learned.
    assert!(dispatched.result.is_ok(), "the stripped repair served");
    assert_eq!(
        provider.inner.calls.load(Ordering::SeqCst),
        2,
        "premise: one carried attempt plus one stripped repair",
    );
    assert_eq!(
        router.learned_capabilities.generation(),
        generation_before + 1,
        "premise: the generation advanced between admission and settlement",
    );
    assert_eq!(router.learned_capability_snapshot().len(), 1);
    assert_eq!(dispatched.meta.learned_capabilities.len(), 1);
    let records: Vec<_> = dispatched
        .meta
        .replay_degradations
        .iter()
        .map(|record| (record.repair_succeeded, record.learned))
        .collect();
    assert_eq!(records, vec![(true, true)]);
}

#[tokio::test]
async fn live_generation_commit_settles_repair_as_learned() {
    // Arrange
    let provider = Arc::new(ReplayMockProvider::new());
    let router = router_from_toml(SINGLE_TARGET_TOML, provider.clone());

    // Act
    let dispatched = dispatch_one_repair(&router).await;

    // Assert -- with no reload in between, the repair persists the negative
    // and reports it learned.
    assert!(dispatched.result.is_ok(), "the stripped repair served");
    assert!(
        !router.learned_capability_snapshot().is_empty(),
        "the commit persisted the negative",
    );
    assert_eq!(dispatched.meta.learned_capabilities.len(), 1);
    let records: Vec<_> = dispatched
        .meta
        .replay_degradations
        .iter()
        .map(|record| (record.repair_succeeded, record.learned))
        .collect();
    assert_eq!(records, vec![(true, true)]);
}

#[tokio::test]
async fn cross_account_rejection_of_a_gray_artifact_repairs_once_and_learns_nothing() {
    // Arrange -- an artifact whose scheme is unestablished for the lane,
    // rejected with the captured cross-account body.
    let provider = Arc::new(ReplayMockProvider::rejecting_carried_with(
        CROSS_ACCOUNT_REJECT_BODY,
    ));
    let router = router_from_toml(SINGLE_TARGET_TOML, provider.clone());

    // Act
    let dispatched = router
        .complete_with_options(
            req_carrying(OPENAI_RESPONSES_V1),
            super::super::RouterOptions::default(),
        )
        .await;

    // Assert -- the mock serves only a request with no reasoning left, so
    // success on the second call proves the same target was re-dispatched
    // stripped.
    assert!(dispatched.result.is_ok(), "the stripped repair served");
    assert_eq!(
        provider.calls.load(Ordering::SeqCst),
        2,
        "one carried attempt plus one stripped repair",
    );
    let records: Vec<_> = dispatched
        .meta
        .replay_degradations
        .iter()
        .map(|record| record.repair_succeeded)
        .collect();
    assert_eq!(records, vec![true]);
    assert!(dispatched.meta.learned_capabilities.is_empty());
    assert!(router.learned_capability_snapshot().is_empty());
}

#[tokio::test]
async fn cross_account_body_with_no_artifact_carried_takes_the_ordinary_path() {
    // Arrange -- the captured body, on a request that carried no reasoning.
    let provider = Arc::new(ReplayMockProvider::answering_400(CROSS_ACCOUNT_REJECT_BODY));
    let router = router_from_toml(SINGLE_TARGET_TOML, provider.clone());
    let mut bare_turn = assistant_with_artifact(OPENAI_RESPONSES_V1);
    bare_turn.reasoning_details.clear();
    let req = ChatRequest {
        model: "m1".into(),
        messages: vec![bare_turn].into(),
        ..Default::default()
    };

    // Act
    let dispatched = router
        .complete_with_options(req, super::super::RouterOptions::default())
        .await;

    // Assert -- one call, no repair record, nothing learned.
    assert!(dispatched.result.is_err());
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    assert!(dispatched.meta.replay_degradations.is_empty());
    assert!(router.learned_capability_snapshot().is_empty());
}

#[tokio::test]
async fn cross_account_anchor_embedded_mid_message_is_not_a_replay_rejection() {
    // Arrange -- same type and code, carried gray artifact, but the anchor
    // does not open the message.
    let provider = Arc::new(ReplayMockProvider::answering_400(
        CROSS_ACCOUNT_NEAR_MISS_BODY,
    ));
    let router = router_from_toml(SINGLE_TARGET_TOML, provider.clone());

    // Act
    let dispatched = router
        .complete_with_options(
            req_carrying(OPENAI_RESPONSES_V1),
            super::super::RouterOptions::default(),
        )
        .await;

    // Assert -- the ordinary bad-request path: one call, no repair.
    assert!(dispatched.result.is_err());
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    assert!(dispatched.meta.replay_degradations.is_empty());
}
