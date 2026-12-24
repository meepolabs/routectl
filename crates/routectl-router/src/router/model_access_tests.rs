//! A model one Codex account may not use, across whole requests: two accounts
//! on one endpoint, one model per `[models]` entry, every dial recorded in
//! order. The upstream answers the committed refusal for each (account,
//! model) pair a test restricts and serves everything else.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures::stream::{self, BoxStream, StreamExt};
use parking_lot::Mutex;
use routectl_core::capability::{EvidenceSource, FailurePhase, MODEL_ACCESS, SignalTier};
use routectl_core::{
    ChatChunk, ChatRequest, ChatResponse, Error, Provider, Result, TokenCount, ToolDef,
    UpstreamBody,
};
use serde_json::{Value, json};

use super::class_observe::DispatchSurface;
use super::scripted_provider_test_support::{content_chunk, ok_response};
use super::{Router, RouterOptions};
use crate::config::{AliasValue, Config, PoolEntry, ProviderEntry};
use crate::feature_keys::derive_feature_keys;
use crate::learned_capability::{LearnKey, NegativeEvidence};
use crate::resolved::ResolvedModel;
use crate::seat_pool::SeatTarget;

const ENTRY_A: &str = "acct-a";
const ENTRY_B: &str = "acct-b";
const MODEL_X: &str = "gpt-x";
const MODEL_Y: &str = "gpt-y";

const REFUSAL_FIXTURE: &str = include_str!(
    "../../tests/fixtures/rejections/openai-responses/model-not-supported-chatgpt-account-codex.json"
);
const FIXTURE_MODEL: &str = "gpt-4o";

/// The committed refusal, about `upstream`, as the provider surfaces it.
fn refusal(upstream: &str) -> Error {
    codex_error(400, &refusal_body(upstream))
}

/// An upstream error with the classifiers the provider lifts from `body`.
fn codex_error(status: u16, body: &str) -> Error {
    let parsed: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    let lift = |pointer: &str| parsed.pointer(pointer)?.as_str().map(str::to_string);
    Error::upstream_with_body(
        "codex",
        status,
        UpstreamBody::new(body),
        None,
        lift("/error/type"),
        lift("/error/code"),
    )
}

type DuringDial = Box<dyn FnOnce() + Send>;

/// The Codex endpoint both accounts share.
#[derive(Default)]
struct Upstream {
    /// Runs once, while the next dial is in flight.
    during_dial: Mutex<Option<DuringDial>>,
    /// Answers every dial instead, when set.
    answer_all: Mutex<Option<(u16, String)>>,
    /// The (entry, model) pairs it refuses.
    restricted: Mutex<BTreeSet<(&'static str, &'static str)>>,
    /// Every dial it took, as `entry/model`, in order.
    dials: Mutex<Vec<String>>,
}

impl Upstream {
    fn during_next_dial(&self, act: impl FnOnce() + Send + 'static) {
        *self.during_dial.lock() = Some(Box::new(act));
    }

    fn lift(&self, entry: &'static str, model: &'static str) {
        self.restricted.lock().remove(&(entry, model));
    }

    fn restrict(&self, entry: &'static str, model: &'static str) {
        self.restricted.lock().insert((entry, model));
    }

    fn take_dials(&self) -> Vec<String> {
        std::mem::take(&mut *self.dials.lock())
    }
}

/// One account's provider instance.
struct Account {
    entry: &'static str,
    upstream: Arc<Upstream>,
}

impl Account {
    fn answer(&self, req: &ChatRequest) -> Result<()> {
        self.upstream
            .dials
            .lock()
            .push(format!("{}/{}", self.entry, req.model));
        if let Some((status, body)) = self.upstream.answer_all.lock().as_ref() {
            return Err(codex_error(*status, body));
        }
        let refused = self
            .upstream
            .restricted
            .lock()
            .iter()
            .any(|(entry, model)| *entry == self.entry && *model == req.model);
        let during = self.upstream.during_dial.lock().take();
        if let Some(act) = during {
            act();
        }
        if refused {
            return Err(refusal(&req.model));
        }
        Ok(())
    }
}

#[async_trait]
impl Provider for Account {
    fn id(&self) -> &'static str {
        "codex"
    }
    fn normalize_request(&self, _: &ChatRequest) -> Result<Value> {
        Ok(json!({}))
    }
    fn normalize_response(&self, _: Value) -> Result<ChatResponse> {
        Err(Error::normalize_response("codex", "unused"))
    }
    async fn complete(&self, req: ChatRequest) -> Result<ChatResponse> {
        self.answer(&req).map(|()| ok_response())
    }
    async fn stream(&self, req: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        self.answer(&req)
            .map(|()| stream::iter([Ok(content_chunk())]).boxed())
    }
    async fn count_tokens(&self, req: ChatRequest) -> Result<TokenCount> {
        self.answer(&req).map(|()| TokenCount {
            input_tokens: 1,
            ..Default::default()
        })
    }
}

fn oauth_ref(entry: &str) -> routectl_auth::SecretRef {
    routectl_auth::SecretRef::OAuth {
        provider: "codex".into(),
        label: Some(entry.into()),
    }
}

fn base_config() -> Config {
    let mut config = Config::default();
    config.retry.initial_backoff_ms = 0;
    config.retry.jitter_ms = 0;
    for entry in [ENTRY_A, ENTRY_B] {
        config.providers.insert(
            entry.into(),
            ProviderEntry::openai_responses(oauth_ref(entry).to_string()),
        );
    }
    for (alias, chain) in [
        ("x", vec!["x-a", "x-b"]),
        ("y", vec!["y-a", "y-b"]),
        ("x-only-a", vec!["x-a"]),
        ("x-only-b", vec!["x-b"]),
        ("y-only-a", vec!["y-a"]),
        ("three", vec!["y-b", "x-a", "x-b"]),
    ] {
        config.aliases.insert(
            alias.into(),
            AliasValue::Chain(chain.into_iter().map(String::from).collect()),
        );
    }
    config
}

fn router_on(upstream: &Arc<Upstream>, config: Config) -> Router {
    let mut router = Router::new(Arc::new(config));
    let mut models = BTreeMap::new();
    for (nickname, entry, model) in [
        ("x-a", ENTRY_A, MODEL_X),
        ("x-b", ENTRY_B, MODEL_X),
        ("y-a", ENTRY_A, MODEL_Y),
        ("y-b", ENTRY_B, MODEL_Y),
        ("c", "claude", "claude-c"),
    ] {
        let provider: Arc<dyn Provider> = Arc::new(Account {
            entry,
            upstream: Arc::clone(upstream),
        });
        models.insert(
            nickname.to_string(),
            Arc::new(
                ResolvedModel::new(nickname, entry, provider, model)
                    .with_auth_secret_ref(oauth_ref(entry)),
            ),
        );
    }
    router.install_resolved_models(models);
    router
}

#[derive(Clone, Copy, Debug)]
enum Mode {
    Whole,
    Stream,
}

const MODES: [Mode; 2] = [Mode::Whole, Mode::Stream];

fn request(model: &str) -> ChatRequest {
    ChatRequest {
        model: model.into(),
        max_tokens: Some(64),
        messages: Arc::from(vec![routectl_core::test_utils::user_msg("hi")]),
        ..Default::default()
    }
}

/// Send one request, reading a stream to its end.
async fn send(router: &Router, model: &str, mode: Mode) -> Result<()> {
    match mode {
        Mode::Whole => router
            .complete_with_options(request(model), RouterOptions::new())
            .await
            .result
            .map(|_| ()),
        Mode::Stream => {
            let mut chunks = router
                .stream_with_options(request(model), RouterOptions::new())
                .await
                .result?;
            while let Some(chunk) = chunks.next().await {
                chunk?;
            }
            Ok(())
        }
    }
}

#[tokio::test]
async fn a_refused_model_is_served_by_a_second_account_on_the_same_endpoint() {
    for mode in MODES {
        // Arrange
        let upstream = Arc::new(Upstream::default());
        upstream.restrict(ENTRY_A, MODEL_X);
        let router = router_on(&upstream, base_config());

        // Act
        let answer = send(&router, "x", mode).await;

        // Assert
        assert_eq!(
            upstream.take_dials(),
            ["acct-a/gpt-x", "acct-b/gpt-x"],
            "{mode:?}: {answer:?}"
        );
        assert!(answer.is_ok(), "{mode:?}: {answer:?}");
    }
}

#[tokio::test]
async fn the_next_request_dials_the_restricted_account_last_and_only_for_that_model() {
    for mode in MODES {
        // Arrange
        let upstream = Arc::new(Upstream::default());
        upstream.restrict(ENTRY_A, MODEL_X);
        let router = router_on(&upstream, base_config());
        send(&router, "x-only-a", mode).await.expect_err("refused");
        upstream.take_dials();

        // Act
        send(&router, "x", mode).await.expect("served");
        send(&router, "y", mode).await.expect("served");

        // Assert
        assert_eq!(
            upstream.take_dials(),
            ["acct-b/gpt-x", "acct-a/gpt-y"],
            "{mode:?}"
        );
    }
}

const KIND: &str = "openai-responses";
const LANE_A_X: &str = "acct-a#gpt-x";
const SEAT_A: &str = "codex#acct-a";

/// The lanes holding a model restriction, sorted.
fn restricted_lanes(router: &Router) -> Vec<String> {
    router
        .learned_capability_snapshot()
        .into_iter()
        .filter(|entry| entry.feature_key == MODEL_ACCESS)
        .map(|entry| entry.state_key)
        .collect()
}

fn plant(router: &Router, lane: &str, feature: &str, phase: FailurePhase) {
    let key = LearnKey {
        state_key: lane,
        feature_key_raw: feature,
        provider_kind: KIND,
    };
    let evidence = NegativeEvidence {
        tier: SignalTier::SelfIdentifying,
        phase,
        source: EvidenceSource::Live,
        evidence_class: None,
    };
    router
        .observe_learned_capability(key, evidence, Instant::now())
        .value()
        .expect("planted");
}

/// A shared endpoint refusing account A model x, and a router on it.
fn restricted_rig(config: Config) -> (Arc<Upstream>, Router) {
    let upstream = Arc::new(Upstream::default());
    upstream.restrict(ENTRY_A, MODEL_X);
    let router = router_on(&upstream, config);
    (upstream, router)
}

/// [`restricted_rig`] after the refusal was learned.
async fn learned_rig(config: Config, mode: Mode) -> (Arc<Upstream>, Router) {
    let (upstream, router) = restricted_rig(config);
    send(&router, "x-only-a", mode).await.expect_err("refused");
    assert_eq!(restricted_lanes(&router), [LANE_A_X], "premise: learned");
    upstream.take_dials();
    (upstream, router)
}

fn lapse(router: &Router) {
    assert!(
        router
            .learned_capabilities
            .expire_keyed(LANE_A_X, MODEL_ACCESS, KIND, Instant::now())
    );
}

/// A replacement for `previous` under `config`, carried over and published
/// as a config reload does it, the forget included.
fn reload_config(previous: &Router, upstream: &Arc<Upstream>, config: Config) -> Arc<Router> {
    let mut next = router_on(upstream, config);
    next.carry_over_runtime_state_from(previous);
    next.carry_over_learned_from(previous);
    let next = Arc::new(next);
    next.publish_probe_incarnation_into(drop);
    next.forget_model_access_of_changed_entries(&previous.config, &next.config);
    next
}

/// What a credentials reload does to a router it does not rebuild.
fn reload_login_of_a(router: &Router) {
    router.forget_model_access_of_seats([SEAT_A]);
    router.lift_oauth_credential_parks([SEAT_A]);
    router.forget_model_access_of_seats([SEAT_A]);
}

fn repointed_config() -> Config {
    let mut config = base_config();
    config.providers.insert(
        ENTRY_A.into(),
        ProviderEntry::openai_responses(oauth_ref("acct-z").to_string()),
    );
    config
}

const fn learning_off(mut config: Config) -> Config {
    config.capability.enabled = false;
    config
}

/// The committed body with one member replaced, or removed for `None`.
fn edited(pointer: &str, value: Option<Value>) -> String {
    let fixture: Value = serde_json::from_str(REFUSAL_FIXTURE).expect("fixture json");
    let mut body: Value =
        serde_json::from_str(fixture["body"].as_str().expect("a body")).expect("body json");
    let (parent, member) = pointer.rsplit_once('/').expect("a pointer");
    let object = body
        .pointer_mut(parent)
        .and_then(Value::as_object_mut)
        .expect("the parent object");
    match value {
        Some(value) => object.insert(member.into(), value),
        None => object.remove(member),
    };
    body.to_string()
}

/// Every committed rejection of every provider, as `(name, status, body)`.
fn committed_rejections() -> Vec<(String, u16, String)> {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/rejections");
    let mut found = Vec::new();
    for folder in std::fs::read_dir(root).expect("fixtures").flatten() {
        for file in std::fs::read_dir(folder.path())
            .expect("a folder")
            .flatten()
        {
            let text = std::fs::read_to_string(file.path()).expect("a fixture");
            let fixture: Value = serde_json::from_str(&text).expect("fixture json");
            let status = fixture["status"].as_u64().expect("a status");
            found.push((
                file.file_name().to_string_lossy().into_owned(),
                u16::try_from(status).expect("u16"),
                fixture["body"].as_str().unwrap_or_default().to_string(),
            ));
        }
    }
    found
}

/// Whether the router reads `(status, body)` as the refusal of `model` on
/// account A's target.
fn recognizes(status: u16, body: &str, model: &str) -> bool {
    let (_upstream, router) = restricted_rig(base_config());
    let mut target = router
        .dispatch_chain("x-only-a", None)
        .expect("resolves")
        .remove(0);
    target.upstream = model.into();
    router.is_model_refusal(&target, &codex_error(status, body))
}

#[test]
fn only_the_whole_committed_refusal_of_the_targets_model_is_recognized() {
    let accepted: Vec<String> = committed_rejections()
        .into_iter()
        .filter(|(_, status, body)| recognizes(*status, body, FIXTURE_MODEL))
        .map(|(name, ..)| name)
        .collect();
    assert_eq!(accepted, ["model-not-supported-chatgpt-account-codex.json"]);

    let whole = edited("/unread", Some(json!(1)));
    let longer = json!(
        "The 'gpt-4o' model is not supported when using Codex with a ChatGPT account. Upgrade."
    );
    for (name, status, body, model, expected) in [
        (
            "control: an extra member",
            400,
            whole.clone(),
            FIXTURE_MODEL,
            true,
        ),
        ("another model asked", 400, whole.clone(), MODEL_X, false),
        ("401", 401, whole.clone(), FIXTURE_MODEL, false),
        ("403", 403, whole.clone(), FIXTURE_MODEL, false),
        ("404", 404, whole.clone(), FIXTURE_MODEL, false),
        ("422", 422, whole, FIXTURE_MODEL, false),
        (
            "no detail",
            400,
            edited("/detail", None),
            FIXTURE_MODEL,
            false,
        ),
        (
            "longer detail",
            400,
            edited("/detail", Some(longer.clone())),
            FIXTURE_MODEL,
            false,
        ),
        (
            "longer message",
            400,
            edited("/error/message", Some(longer)),
            FIXTURE_MODEL,
            false,
        ),
        (
            "other code",
            400,
            edited("/error/code", Some(json!("x"))),
            FIXTURE_MODEL,
            false,
        ),
        (
            "other type",
            400,
            edited("/error/type", Some(json!("x"))),
            FIXTURE_MODEL,
            false,
        ),
        ("no body", 400, String::new(), FIXTURE_MODEL, false),
    ] {
        assert_eq!(recognizes(status, &body, model), expected, "{name}");
    }
}

#[tokio::test]
async fn any_other_400_still_skips_every_account_on_the_endpoint_and_teaches_nothing() {
    for (name, body) in [
        ("bare model_not_found", edited("/detail", None)),
        ("another model named", refusal_body(FIXTURE_MODEL)),
        ("generic", edited("/error/code", Some(Value::Null))),
    ] {
        for mode in MODES {
            // Arrange
            let upstream = Arc::new(Upstream::default());
            *upstream.answer_all.lock() = Some((400, body.clone()));
            let router = router_on(&upstream, base_config());

            // Act
            let answer = send(&router, "x", mode).await;

            // Assert
            assert!(answer.is_err(), "{name} {mode:?}");
            assert_eq!(upstream.take_dials(), ["acct-a/gpt-x"], "{name} {mode:?}");
            assert!(restricted_lanes(&router).is_empty(), "{name} {mode:?}");
        }
    }
}

fn refusal_body(upstream: &str) -> String {
    let fixture: Value = serde_json::from_str(REFUSAL_FIXTURE).expect("fixture json");
    fixture["body"]
        .as_str()
        .expect("a body")
        .replace(FIXTURE_MODEL, upstream)
}

#[tokio::test]
async fn only_a_stored_codex_login_sending_its_own_account_id_learns() {
    let own = oauth_ref(ENTRY_A).to_string();
    let entry = |credential: &str, account: Option<&str>| {
        let entry = ProviderEntry::openai_responses(credential);
        match account {
            Some(named) => entry.with_account_id_ref(named),
            None => entry,
        }
    };
    let mut other_host = entry(&own, None);
    other_host.base_url = Some("https://api.openai.com/v1".into());
    for (name, provider, learns) in [
        ("its own login", entry(&own, None), true),
        (
            "account id from the same login",
            entry(&own, Some(&own)),
            true,
        ),
        (
            "account id from another login",
            entry(&own, Some("oauth://codex#other")),
            false,
        ),
        (
            "account id from a static source",
            entry(&own, Some("env://ACCOUNT")),
            false,
        ),
        (
            "static key",
            entry("env://KEY", Some("env://ACCOUNT")),
            false,
        ),
        (
            "another vendor's login",
            entry("oauth://anthropic", None),
            false,
        ),
        ("another host", other_host, false),
    ] {
        // Arrange
        let mut config = base_config();
        config.providers.insert(ENTRY_A.into(), provider);
        let (_upstream, router) = restricted_rig(config);

        // Act
        send(&router, "x-only-a", Mode::Whole)
            .await
            .expect_err("refused");

        // Assert
        assert_eq!(!restricted_lanes(&router).is_empty(), learns, "{name}");
    }
}

#[tokio::test]
async fn only_restricted_targets_move_to_the_tail_and_the_rest_keep_their_order() {
    // Arrange
    let (_upstream, router) = learned_rig(base_config(), Mode::Whole).await;

    // Act
    let (chain, _admissions) = router
        .dispatch_chain_for_request(&request("three"), DispatchSurface::Complete)
        .expect("a chain");

    // Assert
    let order: Vec<&str> = chain.iter().filter_map(|t| t.nickname.as_deref()).collect();
    assert_eq!(order, ["y-b", "x-b", "x-a"]);
}

#[tokio::test]
async fn with_every_account_restricted_each_is_dialed_and_the_client_gets_the_upstream_answer() {
    for mode in MODES {
        // Arrange
        let (upstream, router) = restricted_rig(base_config());
        upstream.restrict(ENTRY_B, MODEL_X);
        send(&router, "x", mode).await.expect_err("both refuse");
        assert_eq!(restricted_lanes(&router).len(), 2, "premise: both learned");
        upstream.take_dials();

        // Act
        let refused = send(&router, "x", mode).await.expect_err("both refuse");
        let refused_dials = upstream.take_dials();
        upstream.lift(ENTRY_A, MODEL_X);
        let upgraded = send(&router, "x", mode).await;

        // Assert
        assert!(
            matches!(&refused, Error::Upstream { status: 400, body, .. }
                if *body == refusal_body(MODEL_X)),
            "{mode:?}: {refused:?}"
        );
        assert_eq!(refused_dials, ["acct-a/gpt-x", "acct-b/gpt-x"], "{mode:?}");
        assert!(upgraded.is_ok(), "{mode:?}: an upgraded account serves");
        assert_eq!(restricted_lanes(&router), ["acct-b#gpt-x"], "{mode:?}");
    }
}

#[tokio::test]
async fn a_lapsed_restriction_is_rechecked_once_and_a_refusal_still_reaches_the_second_account() {
    for mode in MODES {
        // Arrange
        let (upstream, router) = learned_rig(base_config(), mode).await;
        lapse(&router);

        // Act
        let recheck = send(&router, "x", mode).await;
        let after = send(&router, "x", mode).await;

        // Assert
        assert!(recheck.is_ok() && after.is_ok(), "{mode:?}");
        assert_eq!(
            upstream.take_dials(),
            ["acct-a/gpt-x", "acct-b/gpt-x", "acct-b/gpt-x"],
            "{mode:?}: rechecked, then restricted again"
        );
    }
}

#[tokio::test]
async fn a_served_recheck_clears_the_restriction_and_reports_no_ledger_row() {
    for mode in MODES {
        // Arrange
        let (upstream, router) = learned_rig(base_config(), mode).await;
        lapse(&router);
        upstream.lift(ENTRY_A, MODEL_X);

        // Act
        send(&router, "x", mode).await.expect("served");
        send(&router, "x", mode).await.expect("served");

        // Assert
        assert_eq!(upstream.take_dials(), ["acct-a/gpt-x"; 2], "{mode:?}");
        assert!(restricted_lanes(&router).is_empty(), "{mode:?}");
    }
}

#[tokio::test]
async fn neither_learning_nor_clearing_rides_out_to_the_ledger() {
    // Arrange
    let (upstream, router) = restricted_rig(base_config());

    // Act
    let learned = router
        .complete_with_options(request("x-only-a"), RouterOptions::new())
        .await;
    let resident = restricted_lanes(&router);
    upstream.lift(ENTRY_A, MODEL_X);
    lapse(&router);
    let cleared = router
        .complete_with_options(request("x-only-a"), RouterOptions::new())
        .await;

    // Assert
    assert_eq!(resident, [LANE_A_X], "premise: learned");
    assert!(restricted_lanes(&router).is_empty(), "premise: cleared");
    for (name, meta) in [("learned", learned.meta), ("cleared", cleared.meta)] {
        assert!(meta.learned_capabilities.is_empty(), "{name}");
        assert!(meta.cleared_capabilities.is_empty(), "{name}");
        assert!(meta.capability_observations.is_empty(), "{name}");
    }
}

#[tokio::test]
async fn a_served_request_clears_only_its_own_account_and_model_before_expiry() {
    for mode in MODES {
        // Arrange
        let (upstream, router) = restricted_rig(base_config());
        upstream.restrict(ENTRY_A, MODEL_Y);
        upstream.restrict(ENTRY_B, MODEL_X);
        for alias in ["x-only-a", "x-only-b", "y-only-a"] {
            send(&router, alias, mode).await.expect_err("refused");
        }
        assert_eq!(restricted_lanes(&router).len(), 3, "premise: all learned");
        upstream.lift(ENTRY_A, MODEL_X);

        // Act
        send(&router, "x-only-a", mode).await.expect("served");

        // Assert
        assert_eq!(
            restricted_lanes(&router),
            ["acct-a#gpt-y", "acct-b#gpt-x"],
            "{mode:?}"
        );
    }
}

/// What replaces account A's login while an attempt is in flight.
#[derive(Clone, Copy, Debug)]
enum Change {
    Nothing,
    CredentialsReload,
    ConfigReload,
}

/// Dispatch to account A alone while `change` lands during the dial, then
/// `after` runs. Returns the router serving afterwards.
async fn answered_across(
    change: Change,
    upstream: &Arc<Upstream>,
    router: Router,
    mode: Mode,
    after: fn(&Router),
) -> Arc<Router> {
    let router = Arc::new(router);
    let current = Arc::new(Mutex::new(Arc::clone(&router)));
    let (held, slot, dialed) = (router.clone(), current.clone(), upstream.clone());
    upstream.during_next_dial(move || {
        match change {
            Change::Nothing => {}
            Change::CredentialsReload => reload_login_of_a(&held),
            Change::ConfigReload => {
                let generation = held.credential_generation_for_tests("x-a");
                *slot.lock() = reload_config(&held, &dialed, repointed_config());
                assert_eq!(
                    held.credential_generation_for_tests("x-a"),
                    generation,
                    "premise: a config reload advances no login's generation"
                );
            }
        }
        after(&slot.lock());
    });
    let _ = send(&router, "x-only-a", mode).await;
    current.lock().clone()
}

#[tokio::test]
async fn a_refusal_answering_across_a_login_change_teaches_nothing() {
    for mode in MODES {
        for (change, learned) in [
            (Change::Nothing, 1),
            (Change::CredentialsReload, 0),
            (Change::ConfigReload, 0),
        ] {
            // Arrange
            let (upstream, router) = restricted_rig(base_config());

            // Act
            let current = answered_across(change, &upstream, router, mode, |_| {}).await;

            // Assert
            assert_eq!(
                restricted_lanes(&current).len(),
                learned,
                "{mode:?} {change:?}"
            );
        }
    }
}

#[tokio::test]
async fn a_success_answering_across_a_login_change_clears_nothing_the_new_login_taught() {
    for mode in MODES {
        for (change, remaining) in [
            (Change::Nothing, 0),
            (Change::CredentialsReload, 1),
            (Change::ConfigReload, 1),
        ] {
            // Arrange
            let upstream = Arc::new(Upstream::default());
            let router = router_on(&upstream, base_config());

            // Act
            let current = answered_across(change, &upstream, router, mode, |now| {
                plant(now, LANE_A_X, MODEL_ACCESS, FailurePhase::F2);
            })
            .await;

            // Assert
            assert_eq!(
                restricted_lanes(&current).len(),
                remaining,
                "{mode:?} {change:?}"
            );
        }
    }
}

#[tokio::test]
async fn a_changed_login_is_forgotten_for_its_own_entries_only() {
    // Arrange
    let (upstream, router) = restricted_rig(base_config());
    upstream.restrict(ENTRY_B, MODEL_X);
    send(&router, "x", Mode::Whole).await.expect_err("refused");
    let (_kept, entry_router) = learned_rig(base_config(), Mode::Whole).await;

    // Act
    router.forget_model_access_of_seats([SEAT_A]);
    let mut unrelated = base_config();
    unrelated.providers.remove(ENTRY_B);
    let unchanged = reload_config(&entry_router, &upstream, unrelated);
    let kept = restricted_lanes(&unchanged);
    let repointed = reload_config(&unchanged, &upstream, repointed_config());

    // Assert
    assert_eq!(restricted_lanes(&router), ["acct-b#gpt-x"]);
    assert_eq!(kept, [LANE_A_X], "another entry's change keeps it");
    assert!(restricted_lanes(&repointed).is_empty());
}

#[tokio::test]
async fn with_learning_off_nothing_is_taught_read_or_cleared_but_a_changed_login_is_forgotten() {
    for mode in MODES {
        // Arrange
        let (_unused, never) = restricted_rig(learning_off(base_config()));
        let (upstream, router) = learned_rig(base_config(), mode).await;

        // Act: taught
        send(&never, "x", mode).await.expect("served by b");
        // Act: read, then a success
        let off = reload_config(&router, &upstream, learning_off(base_config()));
        send(&off, "x", mode).await.expect("served by b");
        let read_dials = upstream.take_dials();
        upstream.lift(ENTRY_A, MODEL_X);
        send(&off, "x-only-a", mode).await.expect("served");
        let kept = restricted_lanes(&off);
        // Act: a new login while off
        reload_login_of_a(&off);
        let on = reload_config(&off, &upstream, base_config());

        // Assert
        assert!(restricted_lanes(&never).is_empty(), "{mode:?}: not taught");
        assert_eq!(
            read_dials,
            ["acct-a/gpt-x", "acct-b/gpt-x"],
            "{mode:?}: not read"
        );
        assert_eq!(kept, [LANE_A_X], "{mode:?}: not cleared");
        assert!(restricted_lanes(&on).is_empty(), "{mode:?}: forgotten");
    }
}

#[tokio::test]
async fn an_operator_override_decides_over_the_learned_restriction() {
    for (list, dials, learned) in [
        ("force_supported", vec!["acct-a/gpt-x", "acct-b/gpt-x"], 0),
        ("unsupported", vec!["acct-b/gpt-x"], 0),
    ] {
        // Arrange
        let mut config = base_config();
        config.capability = toml::from_str(&format!(
            "[overrides.{ENTRY_A}]\n{list} = [\"{MODEL_ACCESS}\"]\n"
        ))
        .expect("overrides parse");
        let (upstream, router) = restricted_rig(config);

        // Act
        send(&router, "x", Mode::Whole).await.expect("served by b");

        // Assert
        assert_eq!(upstream.take_dials(), dials, "{list}");
        assert_eq!(restricted_lanes(&router).len(), learned, "{list}");
    }
}

/// A Codex seat is never asked for a token count, so only the re-probe slot
/// a count's chain filter claims can touch the restriction.
#[tokio::test]
async fn a_token_count_leaves_the_restriction_and_its_recheck_to_real_requests() {
    // Arrange
    let mut config = base_config();
    config.providers.insert(
        "claude".into(),
        toml::from_str(
            "format = \"anthropic-messages\"\nbase_url = \"https://api.anthropic.com\"\n\
             credential = \"literal:k\"\nauth = \"x-api-key\"\n",
        )
        .expect("an entry"),
    );
    config.aliases.insert(
        "mixed".into(),
        AliasValue::Chain(vec!["x-a".into(), "c".into()]),
    );
    let (upstream, router) = learned_rig(config, Mode::Whole).await;
    lapse(&router);

    // Act
    router
        .count_tokens(request("mixed"))
        .await
        .expect("counted");
    let counted = upstream.take_dials();
    let kept = restricted_lanes(&router);
    send(&router, "x", Mode::Whole).await.expect("served by b");

    // Assert
    assert_eq!(counted, ["claude/claude-c"]);
    assert_eq!(kept, [LANE_A_X]);
    assert_eq!(
        upstream.take_dials(),
        ["acct-a/gpt-x", "acct-b/gpt-x"],
        "the recheck slot is free again"
    );
}

#[tokio::test]
async fn a_pool_serves_a_refused_model_from_its_next_account_and_remembers_which_refused() {
    for mode in MODES {
        // Arrange
        let mut config = base_config();
        config.pools.insert(
            "both".into(),
            PoolEntry::new(vec![ENTRY_A.into(), ENTRY_B.into()]),
        );
        let (upstream, mut router) = restricted_rig(config);
        let account = |entry| -> Arc<dyn Provider> {
            Arc::new(Account {
                entry,
                upstream: Arc::clone(&upstream),
            })
        };
        let seats = [ENTRY_A, ENTRY_B]
            .map(|e| SeatTarget::new(e.into(), account(e), Some(oauth_ref(e)), false));
        let pooled = ResolvedModel::new("pooled", "both", account(ENTRY_A), MODEL_X)
            .with_seats(Arc::from(seats.to_vec()));
        router.install_resolved_models(BTreeMap::from([("pooled".into(), Arc::new(pooled))]));

        // Act
        send(&router, "pooled", mode).await.expect("served by b");
        send(&router, "pooled", mode).await.expect("served by b");

        // Assert
        let mut dials = upstream.take_dials();
        assert_eq!(dials.pop().as_deref(), Some("acct-b/gpt-x"), "{mode:?}");
        assert!(
            dials.ends_with(&["acct-b/gpt-x".into()]),
            "{mode:?}: {dials:?}"
        );
        assert!(
            dials.len() <= 2,
            "{mode:?}: a is dialed at most once: {dials:?}"
        );
    }
}

#[tokio::test]
async fn a_restricted_target_keeps_the_strips_another_learned_fact_gives_it() {
    // Arrange
    let (_upstream, router) = learned_rig(base_config(), Mode::Whole).await;
    plant(&router, LANE_A_X, "advisor", FailurePhase::F1);
    let mut req = request("x");
    req.tools = Some(vec![ToolDef::Other(json!({"type": "advisor"}))]);

    // Act
    let (chain, _admissions) = router
        .dispatch_chain_for_request(&req, DispatchSurface::Complete)
        .expect("a chain");

    // Assert
    let seen: Vec<(&str, usize)> = chain
        .iter()
        .map(|t| (t.provider_name.as_str(), t.strip_capabilities.len()))
        .collect();
    assert_eq!(seen, [(ENTRY_B, 0), (ENTRY_A, 1)]);
}

#[test]
fn a_client_tool_type_never_becomes_the_model_key() {
    for (tool_type, expected) in [
        ("model_access", None),
        ("model_access_20250305", None),
        ("vendor.model_access", None),
        ("model_access_v2", Some("model_access_v2")),
    ] {
        let tools = [ToolDef::Other(json!({"type": tool_type}))];
        let keys = derive_feature_keys(&tools, None, None);
        assert_eq!(keys.first().map(String::as_str), expected, "{tool_type}");
    }
}

#[tokio::test]
async fn a_restriction_expires_on_the_ordinary_decay_window() {
    // Arrange
    let mut config = base_config();
    config.capability.decay_hours = 3;
    let (_upstream, router) = learned_rig(config, Mode::Whole).await;

    // Act
    let entry = router.learned_capability_snapshot().remove(0);

    // Assert
    assert_eq!(
        entry.expires_at.duration_since(entry.last_seen),
        Duration::from_hours(3)
    );
}
