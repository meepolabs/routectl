//! The per-target withheld beta set: its precedence chain, its probe
//! admissions, its scope, and its path onto every attempt's
//! `RoutectlInternal`.

use std::sync::Arc;
use std::time::Instant;

use futures::StreamExt;
use parking_lot::Mutex;
use routectl_core::capability::{EvidenceSource, FailurePhase, SignalTier};
use routectl_core::{
    ChatChunk, ChatRequest, ChatResponse, Error, Provider, Result, TokenCount, Usage,
};
use serde_json::json;

use super::super::{DispatchTarget, Router};
use crate::beta_capability::beta_capability_key;
use crate::capability_precedence::CellContext;
use crate::config::{Config, OverrideEntry, ProviderEntry};
use crate::learned_capability::{EntryVerdict, ExportedEntry, ProbeClaim};
use crate::override_registry::OverrideVerdict;
use crate::resolved::ResolvedModel;
use crate::router::class_observe::DispatchSurface;
use crate::router::dispatch_carries_out;
use crate::state_key::StateKey;

const BEDROCK: &str = "bedrock";

/// The fixture seed every test but the first-contact one runs under.
const FIXTURE_SEED: &[&str] = &["fx-pinned", "fx-forced", "fx-learned-pos", "fx-seed-only"];

/// Records every request a dispatch hands it, on every surface.
struct RecordingProvider {
    seen: Mutex<Vec<ChatRequest>>,
}

impl RecordingProvider {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            seen: Mutex::new(Vec::new()),
        })
    }

    fn withheld(&self) -> Vec<Vec<String>> {
        self.seen
            .lock()
            .iter()
            .map(|req| req.routectl_internal.withheld_betas.to_vec())
            .collect()
    }
}

#[async_trait::async_trait]
impl Provider for RecordingProvider {
    fn id(&self) -> &'static str {
        "recording"
    }
    fn normalize_request(&self, _: &ChatRequest) -> Result<serde_json::Value> {
        Ok(json!({}))
    }
    fn normalize_response(&self, _: serde_json::Value) -> Result<ChatResponse> {
        Err(Error::normalize_response("recording", "unused"))
    }
    async fn complete(&self, req: ChatRequest) -> Result<ChatResponse> {
        self.seen.lock().push(req);
        Ok(ChatResponse {
            model: "wire".to_string(),
            usage: Some(Usage::default()),
            ..Default::default()
        })
    }
    async fn stream(
        &self,
        req: ChatRequest,
    ) -> Result<futures::stream::BoxStream<'static, Result<ChatChunk>>> {
        self.seen.lock().push(req);
        let chunk = ChatChunk {
            choices: vec![routectl_core::ChunkChoice {
                index: 0,
                delta: routectl_core::ChunkDelta {
                    content: Some("ok".into()),
                    ..Default::default()
                },
                finish_reason: None,
                matched_stop_sequence: None,
            }],
            ..Default::default()
        };
        Ok(futures::stream::iter(vec![Ok(chunk)]).boxed())
    }
    async fn count_tokens(&self, req: ChatRequest) -> Result<TokenCount> {
        self.seen.lock().push(req);
        Ok(TokenCount {
            input_tokens: 5,
            extras: serde_json::Map::new(),
        })
    }
}

/// A router over one `bedrock` entry `bed`, one `openai-compat` entry `oc`
/// and one forwarded `anthropic-api` entry `fw`, with `extra` TOML appended.
/// Runs under [`FIXTURE_SEED`].
fn router(extra: &str) -> Router {
    let mut router = router_with_real_seed(extra);
    router.set_beta_seed_for_tests(FIXTURE_SEED);
    router
}

fn router_with_real_seed(extra: &str) -> Router {
    let body = format!(
        "version = 3\n\
         [providers.bed]\n\
         format = \"bedrock-invoke\"\n\
         cloud = {{ name = \"aws\", region = \"us-east-1\" }}\n\
         credential = \"aws://chain\"\n\
         auth = \"aws-sigv4\"\n\
         header_extras = {{ \"anthropic-beta\" = \"fx-pinned\" }}\n\
         [providers.oc]\n\
         format = \"openai-chat\"\n\
         base_url = \"https://example.test/v1\"\n\
         credential = \"literal:k\"\n\
         auth = \"bearer\"\n\
         [providers.fw]\n\
         format = \"anthropic-messages\"\n\
         base_url = \"https://api.anthropic.com\"\n\
         credential = \"forwarded\"\n\
         auth = \"bearer\"\n\
         {extra}"
    );
    let config: Config = toml::from_str(&body).expect("fixture config parses");
    Router::new(Arc::new(config))
}

fn capability(enabled: bool) -> String {
    format!("[capability]\nenabled = {enabled}\n")
}

fn target_on(router: &Router, provider_name: &str) -> DispatchTarget {
    let provider: Arc<dyn Provider> = RecordingProvider::new();
    let model = ResolvedModel::new("m", provider_name, provider, "anthropic.claude-test-v1:0");
    router
        .expand_chain_to_targets(vec![Arc::new(model)], None)
        .pop()
        .expect("a non-seat model expands to one target")
}

fn lane_of(target: &DispatchTarget) -> String {
    target
        .learned_key("")
        .expect("the fixture target has a lane")
        .to_string()
}

fn key(flag: &str) -> String {
    beta_capability_key(flag).expect("fixture flags are well formed")
}

fn seed_negative(router: &Router, target: &DispatchTarget, flag: &str) {
    router.learned_capabilities.observe(
        crate::learned_capability::LearnKey {
            state_key: &lane_of(target),
            feature_key_raw: &key(flag),
            provider_kind: BEDROCK,
        },
        crate::learned_capability::NegativeEvidence {
            tier: SignalTier::SelfIdentifying,
            phase: FailurePhase::F1,
            source: EvidenceSource::Live,
            evidence_class: None,
        },
        Instant::now(),
    );
}

fn seed_positive(router: &Router, target: &DispatchTarget, flag: &str) {
    router.learned_capabilities.observe_positive(
        &lane_of(target),
        &key(flag),
        BEDROCK,
        EvidenceSource::Live,
        None,
        Instant::now(),
    );
}

/// A negative whose decay has already lapsed, so the next read claims its
/// single re-probe slot.
fn seed_lapsed_negative(router: &Router, target: &DispatchTarget, flag: &str) {
    let base = Instant::now();
    router
        .learned_capabilities
        .import_entries(vec![ExportedEntry {
            provider_kind: BEDROCK.into(),
            state_key: lane_of(target),
            feature_key: key(flag),
            verdict: EntryVerdict::Negative,
            signal: SignalTier::SelfIdentifying,
            observations: 1,
            first_seen: base,
            last_seen: base,
            expires_at: base,
            evidence_class: None,
            phase: FailurePhase::F1,
            source: EvidenceSource::Live,
            in_flight: false,
            consecutive_failed_probes: 0,
        }]);
}

fn betas(flags: &[&str]) -> ChatRequest {
    ChatRequest {
        model: "m".into(),
        messages: vec![].into(),
        anthropic_beta: flags.iter().map(ToString::to_string).collect(),
        ..Default::default()
    }
}

fn withheld(router: &Router, target: &DispatchTarget, flags: &[&str]) -> Vec<String> {
    let mut admissions = Vec::new();
    let out = router.withheld_betas_for_target(
        target,
        &betas(flags),
        ProbeClaim::Claim,
        &mut admissions,
        Instant::now(),
    );
    assert!(admissions.is_empty(), "no fixture here lapses a negative");
    out
}

#[test]
fn precedence_runs_pin_then_override_then_learned_then_seed() {
    // Arrange -- one flag per row, each carrying the tier under test plus
    // every weaker tier that would decide the other way.
    let overrides = "[capability.overrides.bed]\n\
                     force_supported = [\"beta:fx-forced\"]\n\
                     unsupported = [\"beta:fx-pinned\", \"beta:fx-override-off\"]\n";
    let router = router(&format!("{}{overrides}", capability(true)));
    let target = target_on(&router, "bed");
    seed_negative(&router, &target, "fx-pinned");
    seed_negative(&router, &target, "fx-forced");
    seed_positive(&router, &target, "fx-override-off");
    seed_negative(&router, &target, "fx-learned-neg");
    seed_positive(&router, &target, "fx-pos-then-neg");
    seed_negative(&router, &target, "fx-pos-then-neg");
    seed_positive(&router, &target, "fx-learned-pos");
    let rows: &[(&str, bool)] = &[
        // pin beats an unsupported override, a learned negative and the seed
        ("fx-pinned", false),
        // force_supported beats a learned negative and the seed
        ("fx-forced", false),
        // an unsupported override beats a learned positive
        ("fx-override-off", true),
        // a learned negative withholds a flag the seed does not name
        ("fx-learned-neg", true),
        // a negative observed after a positive supersedes it
        ("fx-pos-then-neg", true),
        // a learned positive beats the seed
        ("fx-learned-pos", false),
        // the seed alone withholds
        ("fx-seed-only", true),
        // no tier speaks
        ("fx-unknown", false),
    ];
    let flags: Vec<&str> = rows.iter().map(|(flag, _)| *flag).collect();

    // Act
    let out = withheld(&router, &target, &flags);

    // Assert
    for (flag, expect_withheld) in rows {
        assert_eq!(
            out.iter().any(|w| w == flag),
            *expect_withheld,
            "row {flag}: withheld set {out:?}",
        );
    }
}

#[test]
fn verdict_reads_the_trimmed_flag_and_each_comma_separated_piece() {
    // Arrange -- an unsupported override on one flag no other tier names.
    let overrides = "[capability.overrides.bed]\nunsupported = [\"beta:fx-override-off\"]\n";
    let router = router(&format!("{}{overrides}", capability(true)));
    let target = target_on(&router, "bed");
    let rows: &[(&str, &str, &[&str])] = &[
        ("clean", "fx-override-off", &["fx-override-off"]),
        ("padded", " fx-override-off ", &["fx-override-off"]),
        (
            "comma-joined",
            "fx-unknown,fx-override-off",
            &["fx-unknown,fx-override-off"],
        ),
        ("untouched flag", " fx-unknown ", &[]),
    ];

    for (name, entry, expected) in rows {
        // Act
        let out = withheld(&router, &target, &[entry]);

        // Assert -- the withheld spelling is the trimmed entry the overlay ships.
        assert_eq!(out, *expected, "row {name}");
    }
}

#[test]
fn a_multi_piece_entry_never_claims_a_re_probe_slot() {
    // Arrange -- a lapsed negative on one piece of a comma-joined entry.
    let router = router(&capability(true));
    let target = target_on(&router, "bed");
    seed_lapsed_negative(&router, &target, "fx-seed-only");
    let mut admissions = Vec::new();

    // Act
    let out = router.withheld_betas_for_target(
        &target,
        &betas(&["fx-unknown,fx-seed-only"]),
        ProbeClaim::Claim,
        &mut admissions,
        Instant::now(),
    );

    // Assert
    assert!(admissions.is_empty(), "a multi-piece entry claimed a slot");
    assert_eq!(out, vec!["fx-unknown,fx-seed-only".to_string()]);
}

#[test]
fn probe_admitted_sends_the_flag_and_yields_exactly_one_admission() {
    // Arrange -- a lapsed negative on a seeded flag.
    let router = router(&capability(true));
    let target = target_on(&router, "bed");
    seed_lapsed_negative(&router, &target, "fx-seed-only");
    let mut admissions = Vec::new();

    // Act
    let out = router.withheld_betas_for_target(
        &target,
        &betas(&["fx-seed-only"]),
        ProbeClaim::Claim,
        &mut admissions,
        Instant::now(),
    );

    // Assert -- the probe sends the flag past the seed and carries its slot.
    assert!(out.is_empty(), "the admitted probe sends the flag: {out:?}");
    assert_eq!(admissions.len(), 1);
    assert_eq!(admissions[0].feature, key("fx-seed-only"));
    assert_eq!(admissions[0].learned_key, lane_of(&target));
    assert_eq!(admissions[0].state_key, target.state_key);
    // The slot is held: a second request reads the negative as acting.
    assert_eq!(
        withheld(&router, &target, &["fx-seed-only"]),
        vec!["fx-seed-only".to_string()],
    );
}

#[test]
fn learning_switch_off_drops_learned_verdicts_but_keeps_the_seed() {
    // Arrange
    let router = router(&capability(false));
    let target = target_on(&router, "bed");
    seed_positive(&router, &target, "fx-learned-pos");
    seed_negative(&router, &target, "fx-learned-neg");
    seed_lapsed_negative(&router, &target, "fx-seed-only");

    // Act
    let out = withheld(
        &router,
        &target,
        &["fx-learned-pos", "fx-learned-neg", "fx-seed-only"],
    );

    // Assert -- seeded flags are withheld, the learned negative is ignored,
    // and no re-probe slot was claimed.
    assert_eq!(out, vec!["fx-learned-pos", "fx-seed-only"]);
}

#[test]
fn a_non_bedrock_target_gets_no_seed() {
    let router = router(&capability(true));
    let target = target_on(&router, "oc");

    let out = withheld(&router, &target, &["fx-seed-only"]);

    assert!(out.is_empty(), "the seed is bedrock-only: {out:?}");
}

#[test]
fn a_forwarded_target_withholds_nothing() {
    // Arrange -- an override that would withhold on any own-credential target.
    let router = router(&format!(
        "{}[capability.overrides.fw]\nunsupported = [\"beta:fx-seed-only\"]\n",
        capability(true),
    ));
    let target = target_on(&router, "fw");
    assert!(target.use_forwarded_credential, "premise: forwarded target");

    let out = withheld(&router, &target, &["fx-seed-only"]);

    assert!(
        out.is_empty(),
        "a forwarded target withholds nothing: {out:?}"
    );
}

/// The same learned refusal on an own-credential entry and on a forwarded one:
/// the shown effect says `removed` only where the flag is withheld.
///
/// Mutation check: drop the forwarded test from `resolution_holds` -> red on
/// the forwarded entry.
#[test]
fn a_learned_refusal_shows_removed_only_where_the_flag_is_withheld() {
    for (entry, effect) in [("bed", Some("removed")), ("fw", None)] {
        // Arrange
        let router = router(&capability(true));
        let target = target_on(&router, entry);
        router.learned_capabilities.observe(
            crate::learned_capability::LearnKey {
                state_key: &lane_of(&target),
                feature_key_raw: &key("fx-unknown"),
                provider_kind: target.provider_kind.expect("a configured entry"),
            },
            crate::learned_capability::NegativeEvidence {
                tier: SignalTier::SelfIdentifying,
                phase: FailurePhase::F1,
                source: EvidenceSource::Live,
                evidence_class: None,
            },
            Instant::now(),
        );

        // Act
        let shown = router.shown_refusal_for_tests(&lane_of(&target), &key("fx-unknown"));
        let out = withheld(&router, &target, &["fx-unknown"]);

        // Assert
        assert_eq!(shown, ("withhold", effect), "{entry}");
        assert_eq!(!out.is_empty(), effect.is_some(), "{entry}: {out:?}");
    }
}

/// An `unsupported` override of a flag on an own-credential entry and on a
/// forwarded one: said to be carried out only where the flag is withheld. An
/// entry the config does not hold carries nothing out.
///
/// Mutation check: drop the forwarded test from `resolution_holds` -> red on
/// the forwarded entry.
#[test]
fn a_flag_override_is_carried_out_only_where_the_flag_is_withheld() {
    use crate::capability_precedence::{Stage, resolve_operator};
    let flag = key("fx-unknown");
    let ctx = CellContext::new(&flag, &crate::config::CapabilityConfig::default(), None, "");
    let Stage::Decided(withhold) = resolve_operator(false, Some(OverrideVerdict::RouteAway), ctx)
    else {
        panic!("premise: an override decides the cell");
    };
    for (entry, is_withheld) in [("bed", true), ("fw", false)] {
        // Arrange
        let router = router(&format!(
            "[capability.overrides.{entry}]\nunsupported = [\"{flag}\"]\n"
        ));
        let target = target_on(&router, entry);
        let lane = StateKey::parse(&lane_of(&target)).expect("a lane key");

        // Act
        let out = withheld(&router, &target, &["fx-unknown"]);
        let is_told = dispatch_carries_out(&router.config, &lane, &flag, &withhold);

        // Assert
        assert_eq!(!out.is_empty(), is_withheld, "{entry}: {out:?}");
        assert_eq!(is_told, is_withheld, "{entry}");
    }
    let gone = StateKey::parse("gone#anthropic.claude-test-v1:0").expect("a lane key");
    let router = router("");
    assert!(!dispatch_carries_out(
        &router.config,
        &gone,
        &flag,
        &withhold
    ));
}

/// The `bed` router with one installed model `m` whose provider records.
fn dispatch_router(seed_fixture: bool) -> (Router, Arc<RecordingProvider>) {
    let mut router = if seed_fixture {
        router("[aliases]\ndefault = \"m\"\n")
    } else {
        router_with_real_seed("[aliases]\ndefault = \"m\"\n")
    };
    let provider = RecordingProvider::new();
    let model = ResolvedModel::new("m", "bed", provider.clone(), "anthropic.claude-test-v1:0");
    router.install_resolved_models(std::iter::once(("m".to_string(), Arc::new(model))).collect());
    (router, provider)
}

#[tokio::test]
async fn the_withheld_set_reaches_every_dispatch_surface_without_feature_keys() {
    // Arrange -- a request with no tool or feature keys at all.
    let (router, provider) = dispatch_router(true);
    let req = betas(&["fx-seed-only", "fx-unknown"]);
    assert!(
        super::super::field_repair::request_feature_keys(
            crate::router::FieldRepairTable::default(),
            &req
        )
        .is_empty(),
        "premise: the request carries zero feature keys",
    );

    // Act
    Box::pin(router.complete(req.clone()))
        .await
        .expect("complete succeeds");
    let stream = Box::pin(router.stream(req.clone()))
        .await
        .expect("stream opens");
    let _: Vec<_> = stream.collect().await;
    Box::pin(router.count_tokens(req))
        .await
        .expect("count_tokens succeeds");

    // Assert
    let expected = vec!["fx-seed-only".to_string()];
    assert_eq!(
        provider.withheld(),
        vec![expected.clone(), expected.clone(), expected],
        "complete, stream and count_tokens each carry the set",
    );
}

/// On some Bedrock models a rejected beta comes back as a bare
/// `invalid beta flag` that names no flag, so no repair can identify what to
/// drop: the shipped seed is the only defense on first contact.
#[tokio::test]
async fn first_contact_seeded_beta_is_withheld_without_a_learned_verdict() {
    let (router, provider) = dispatch_router(false);
    let flag = crate::beta_seed::BEDROCK_BETA_SEED[0];
    assert!(
        router.learned_capability_snapshot().is_empty(),
        "premise: no learned verdict exists",
    );

    Box::pin(router.complete(betas(&[flag])))
        .await
        .expect("complete succeeds");

    assert_eq!(provider.withheld(), vec![vec![flag.to_string()]]);
}

#[tokio::test]
async fn a_probe_payload_never_carries_a_withheld_client_beta() {
    // Arrange -- an attributable anthropic-api lane with one beta withheld by
    // override and one left alone.
    let mut config = Config::default();
    config
        .providers
        .insert("p1".to_string(), ProviderEntry::anthropic_api("literal:k"));
    config.models.insert(
        "m1".to_string(),
        crate::config::ModelEntry::new("p1", "claude-sonnet-4-5"),
    );
    config.aliases.insert(
        "default".to_string(),
        crate::config::AliasValue::Single("m1".to_string()),
    );
    config.capability.overrides.insert(
        "p1".to_string(),
        OverrideEntry {
            unsupported: vec![key("fx-withheld")],
            ..OverrideEntry::default()
        },
    );
    let mut router = Router::new(Arc::new(config));
    let provider = RecordingProvider::new();
    let model = ResolvedModel::new("m1", "p1", provider.clone(), "claude-sonnet-4-5");
    router.install_resolved_models(std::iter::once(("m1".to_string(), Arc::new(model))).collect());
    super::super::probe_test_support::plant_acting_negative(
        &router,
        &crate::state_key::StateKey::new("p1", "claude-sonnet-4-5").expect("lane"),
        super::super::probe_test_support::RECHECK_PATH,
        "anthropic-api",
    );
    let mut admitted = super::super::probe_test_support::grounding_request();
    admitted.model = "m1".into();
    admitted.anthropic_beta = vec!["fx-withheld".to_string(), "fx-kept".to_string()];

    // Act
    Box::pin(router.complete(admitted))
        .await
        .expect("complete succeeds");
    assert_eq!(
        router.run_due_probes().await,
        1,
        "premise: the admitted request activated one probe",
    );

    // Assert -- the probe body (the last recorded call) keeps the other
    // client beta, so the exclusion is specific to the withheld flag.
    let probe = provider
        .seen
        .lock()
        .last()
        .cloned()
        .expect("the probe dialed the provider");
    assert_eq!(probe.anthropic_beta, vec!["fx-kept".to_string()]);
}

#[test]
fn a_lapsed_negative_admission_is_claimed_once_per_chain_pass() {
    // Arrange
    let router = router(&capability(true));
    let target = target_on(&router, "bed");
    seed_lapsed_negative(&router, &target, "fx-unknown");
    let mut admissions = Vec::new();

    // Act -- the chain pass is the production entry.
    let chain = router.withhold_betas_on_chain(
        vec![target],
        &betas(&["fx-unknown", "fx-seed-only"]),
        DispatchSurface::Complete,
        &mut admissions,
    );

    // Assert
    assert_eq!(admissions.len(), 1);
    assert_eq!(chain[0].withheld_betas.to_vec(), vec!["fx-seed-only"]);
}

#[test]
fn each_client_beta_takes_the_registry_entries_lock_once_per_target() {
    // Arrange -- one flag per learned shape: acting negative, verified
    // positive, nothing resident.
    let router = router(&capability(true));
    let target = target_on(&router, "bed");
    seed_negative(&router, &target, "fx-unknown");
    seed_positive(&router, &target, "fx-learned-pos");
    let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let sink = Arc::clone(&count);
    router
        .learned_capabilities
        .set_lock_acquire_hook(Box::new(move |lock| {
            if lock == "entries" {
                sink.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
        }));

    // Act
    let out = withheld(
        &router,
        &target,
        &["fx-unknown", "fx-learned-pos", "fx-other"],
    );

    // Assert
    assert_eq!(out, vec!["fx-unknown".to_string()]);
    assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 3);
}

#[tokio::test]
async fn count_tokens_keeps_a_lapsed_negative_withheld_and_claims_no_probe() {
    // Arrange -- an unseeded flag, so only the lapsed learned negative can
    // withhold it.
    let (router, provider) = dispatch_router(true);
    let target = target_on(&router, "bed");
    seed_lapsed_negative(&router, &target, "fx-unknown");
    let flagged = vec!["fx-unknown".to_string()];

    // Act -- repeated token counts.
    for _ in 0..2 {
        Box::pin(router.count_tokens(betas(&["fx-unknown"])))
            .await
            .expect("count_tokens succeeds");
    }

    // Assert -- each count withholds the flag and none claimed the slot.
    assert_eq!(provider.withheld(), vec![flagged.clone(), flagged]);
    assert_eq!(router.metrics.probe_attempts_total(), 0);

    // Act -- an inference request on the same lane.
    Box::pin(router.complete(betas(&["fx-unknown"])))
        .await
        .expect("complete succeeds");

    // Assert -- the slot was still free, so exactly one probe sends the flag.
    assert_eq!(provider.withheld().last(), Some(&Vec::new()));
    assert_eq!(router.metrics.probe_attempts_total(), 1);
}

fn mark_seed_cleared(router: &Router, target: &DispatchTarget, flag: &str) {
    let _ = router
        .learned_capabilities
        .replay_cleared(&lane_of(target), &key(flag), BEDROCK);
}

/// An acting negative planted without passing through `observe`, so a marker
/// already on the cell stays put beside it.
fn plant_acting_negative(router: &Router, target: &DispatchTarget, flag: &str) {
    let base = Instant::now();
    router
        .learned_capabilities
        .import_entries(vec![ExportedEntry {
            provider_kind: BEDROCK.into(),
            state_key: lane_of(target),
            feature_key: key(flag),
            verdict: EntryVerdict::Negative,
            signal: SignalTier::SelfIdentifying,
            observations: 1,
            first_seen: base,
            last_seen: base,
            expires_at: base + std::time::Duration::from_hours(1),
            evidence_class: None,
            phase: FailurePhase::F1,
            source: EvidenceSource::Live,
            in_flight: false,
            consecutive_failed_probes: 0,
        }]);
}

#[test]
fn a_cleared_seed_is_sent_unless_a_learned_negative_resides() {
    // Arrange
    let router = router(&capability(true));
    let target = target_on(&router, "bed");
    mark_seed_cleared(&router, &target, "fx-seed-only");
    mark_seed_cleared(&router, &target, "fx-learned-pos");
    plant_acting_negative(&router, &target, "fx-learned-pos");
    assert!(
        router.learned_capabilities.seed_cleared(
            &lane_of(&target),
            &key("fx-learned-pos"),
            BEDROCK
        ),
        "premise: the marker sits beside the negative",
    );

    // Act
    let out = withheld(&router, &target, &["fx-seed-only", "fx-learned-pos"]);

    // Assert
    assert_eq!(out, vec!["fx-learned-pos"]);
}

#[test]
fn a_cleared_seed_is_sent_with_the_learning_switch_off() {
    let router = router(&capability(false));
    let target = target_on(&router, "bed");
    mark_seed_cleared(&router, &target, "fx-seed-only");

    let out = withheld(&router, &target, &["fx-seed-only", "fx-learned-pos"]);

    assert_eq!(out, vec!["fx-learned-pos"]);
}

#[test]
fn a_config_only_reload_keeps_a_cleared_seed() {
    // Arrange
    let before = router(&capability(true));
    let target = target_on(&before, "bed");
    mark_seed_cleared(&before, &target, "fx-seed-only");
    let mut after = router(&capability(true));
    assert_eq!(after.catalog_version(), before.catalog_version());
    assert_eq!(after.overlay_revision(), before.overlay_revision());

    // Act
    after.carry_over_learned_from(&before);

    // Assert
    let target = target_on(&after, "bed");
    assert!(withheld(&after, &target, &["fx-seed-only"]).is_empty());
}

/// A learned positive keeps the marker beside it: a seed-withheld flag is
/// never sent, so never re-tested, and losing the marker with the positive
/// would withhold the flag for good once the lane cap evicts that positive.
#[test]
fn a_cleared_seed_stays_sent_after_its_accepted_positive_is_evicted() {
    // Arrange -- marker, a lane one short of its bound, then an accepted
    // positive on the seeded cell as the lane's youngest beta entry.
    let router = router(&capability(true));
    let target = target_on(&router, "bed");
    let lane = lane_of(&target);
    let base = Instant::now();
    mark_seed_cleared(&router, &target, "fx-seed-only");
    let bound = crate::learned_capability::MAX_BETA_ENTRIES_PER_LANE;
    let fill = |n: usize| {
        router.learned_capabilities.observe(
            crate::learned_capability::LearnKey {
                state_key: &lane,
                feature_key_raw: &key(&format!("zz-fill-{n}")),
                provider_kind: BEDROCK,
            },
            crate::learned_capability::NegativeEvidence {
                tier: SignalTier::SelfIdentifying,
                phase: FailurePhase::F1,
                source: EvidenceSource::Live,
                evidence_class: None,
            },
            base + std::time::Duration::from_secs(u64::try_from(n).expect("small")),
        );
    };
    for n in 0..bound - 1 {
        fill(n);
    }
    let accepted = router
        .learned_capabilities
        .observe_accepted_beta_in_generation(
            router.learned_capabilities.generation(),
            &lane,
            &key("fx-seed-only"),
            BEDROCK,
            base + std::time::Duration::from_secs(u64::try_from(bound).expect("small")),
        );
    assert!(accepted.value().is_some(), "premise: the positive lands");

    // Act -- one more new beta negative pushes the lane past its bound.
    fill(bound + 1);

    // Assert
    assert!(
        !router
            .learned_capabilities
            .snapshot()
            .iter()
            .any(|e| e.feature_key == key("fx-seed-only")),
        "premise: the lane cap evicted the positive",
    );
    assert!(withheld(&router, &target, &["fx-seed-only"]).is_empty());
}

fn markers_on(router: &Router) -> Vec<(String, String)> {
    router
        .learned_capabilities
        .seed_clear_snapshot()
        .into_iter()
        .map(|m| (m.state_key, m.provider_kind))
        .collect()
}

#[test]
fn the_owner_sweep_drops_a_marker_whose_entry_was_removed_and_a_re_add_does_not_restore_it() {
    // Arrange
    let before = router(&capability(true));
    let target = target_on(&before, "bed");
    mark_seed_cleared(&before, &target, "fx-seed-only");
    let without_bed: Config = toml::from_str(
        "version = 3\n\
         [providers.oc]\n\
         format = \"openai-chat\"\n\
         base_url = \"https://example.test/v1\"\n\
         credential = \"literal:k\"\n\
         auth = \"bearer\"\n",
    )
    .expect("fixture config parses");
    let mut removed = Router::new(Arc::new(without_bed));
    removed.set_beta_seed_for_tests(FIXTURE_SEED);

    // Act -- remove the entry, then add it back.
    removed.carry_over_learned_from(&before);
    let swept = markers_on(&removed);
    let mut re_added = router(&capability(true));
    re_added.carry_over_learned_from(&removed);

    // Assert
    assert!(swept.is_empty(), "the removal sweeps the marker: {swept:?}");
    let target = target_on(&re_added, "bed");
    assert_eq!(
        withheld(&re_added, &target, &["fx-seed-only"]),
        vec!["fx-seed-only"],
        "the re-added entry starts from the seed",
    );
}

#[test]
fn the_owner_sweep_drops_a_marker_after_a_kind_flip() {
    // Arrange
    let before = router(&capability(true));
    let target = target_on(&before, "bed");
    mark_seed_cleared(&before, &target, "fx-seed-only");
    let flipped: Config = toml::from_str(
        "version = 3\n\
         [providers.bed]\n\
         format = \"anthropic-messages\"\n\
         base_url = \"https://api.anthropic.com\"\n\
         credential = \"literal:k\"\n\
         auth = \"x-api-key\"\n",
    )
    .expect("fixture config parses");
    let mut reloaded = Router::new(Arc::new(flipped));
    reloaded.set_beta_seed_for_tests(FIXTURE_SEED);
    assert_eq!(markers_on(&before).len(), 1, "premise: one marker");

    // Act
    reloaded.carry_over_learned_from(&before);

    // Assert
    assert!(markers_on(&reloaded).is_empty());
}

#[test]
fn the_owner_sweep_keeps_an_owned_marker() {
    let before = router(&capability(true));
    let target = target_on(&before, "bed");
    mark_seed_cleared(&before, &target, "fx-seed-only");
    let mut reloaded = router(&capability(true));

    reloaded.carry_over_learned_from(&before);

    assert_eq!(
        markers_on(&reloaded),
        vec![(lane_of(&target), BEDROCK.to_string())]
    );
}

/// The fixture router with model `m` installed on `bed`, so the lane
/// `target_on(.., "bed")` names is one dispatch reaches.
fn routed_router() -> Router {
    let mut router = router(&capability(true));
    let model = ResolvedModel::new(
        "m",
        "bed",
        RecordingProvider::new(),
        "anthropic.claude-test-v1:0",
    );
    router.install_resolved_models(std::iter::once(("m".to_string(), Arc::new(model))).collect());
    router
}

fn purge_on(router: &Router, target: &DispatchTarget, flag: &str) -> super::super::PurgeOutcome {
    let lane = crate::state_key::StateKey::parse(&lane_of(target)).expect("fixture lane parses");
    router.reserve_learned_capability_purge(&lane, &key(flag))
}

#[test]
fn a_finalized_seed_lift_sends_the_flag_and_carries_its_own_incarnation() {
    // Arrange
    let router = routed_router();
    let target = target_on(&router, "bed");
    let generation = router.registry_generation();

    // Act
    let super::super::PurgeOutcome::SeedLift(lift) = purge_on(&router, &target, "fx-seed-only")
    else {
        panic!("premise: an unlifted seeded flag with nothing resident reserves a lift");
    };
    let settlement = lift.settlement();
    assert_eq!(
        withheld(&router, &target, &["fx-seed-only"]),
        vec!["fx-seed-only"],
        "the seed still withholds until the lift is finalized",
    );
    let events = routectl_testkit::capture_events(|| assert!(router.finalize_seed_lift(lift)));

    // Assert
    assert_eq!(
        settlement.incarnation,
        router.learned_capabilities.incarnation_high_water(),
    );
    assert_ne!(settlement.incarnation, 0);
    assert_eq!(settlement.persistence_generation, generation);
    assert_eq!(settlement.state_key, lane_of(&target));
    assert_eq!(settlement.capability_key, key("fx-seed-only"));
    assert_eq!(settlement.provider_kind, BEDROCK);
    assert!(withheld(&router, &target, &["fx-seed-only"]).is_empty());
    let audit: Vec<_> = events
        .iter()
        .filter(|e| e.field("event") == Some("purge"))
        .collect();
    assert_eq!(audit.len(), 1);
    assert_eq!(audit[0].field("removed"), Some("false"));
    assert_eq!(audit[0].field("seed_lifted"), Some("true"));
    assert!(matches!(
        purge_on(&router, &target, "fx-seed-only"),
        super::super::PurgeOutcome::Absent
    ));
}

#[test]
fn an_abandoned_seed_lift_keeps_the_seed_withholding() {
    let router = routed_router();
    let target = target_on(&router, "bed");
    let super::super::PurgeOutcome::SeedLift(lift) = purge_on(&router, &target, "fx-seed-only")
    else {
        panic!("premise: the lift reserves");
    };

    router.abandon_seed_lift(lift);

    assert_eq!(
        withheld(&router, &target, &["fx-seed-only"]),
        vec!["fx-seed-only"]
    );
    assert!(markers_on(&router).is_empty());
}

#[test]
fn purging_an_unseeded_or_non_bedrock_beta_with_nothing_resident_stays_absent() {
    let router = routed_router();
    let rows = [
        ("unseeded flag on bedrock", "bed", "fx-unknown"),
        ("seeded flag on another kind", "oc", "fx-seed-only"),
    ];

    for (name, provider, flag) in rows {
        let target = target_on(&router, provider);

        let outcome = purge_on(&router, &target, flag);

        assert!(
            matches!(outcome, super::super::PurgeOutcome::Absent),
            "{name}: expected absent",
        );
    }
    assert!(markers_on(&router).is_empty());
}

#[test]
fn purging_a_resident_seeded_negative_stays_a_learned_purge_and_lifts_the_seed() {
    // Arrange
    let router = router(&capability(true));
    let target = target_on(&router, "bed");
    plant_acting_negative(&router, &target, "fx-seed-only");

    // Act
    let super::super::PurgeOutcome::Reserved(reserved) = purge_on(&router, &target, "fx-seed-only")
    else {
        panic!("a resident negative reserves a learned purge, not a lift");
    };
    assert!(router.finalize_learned_capability_purge(reserved));

    // Assert
    assert!(withheld(&router, &target, &["fx-seed-only"]).is_empty());
    assert_eq!(
        markers_on(&router),
        vec![(lane_of(&target), BEDROCK.to_string())]
    );
}

#[test]
fn a_seed_lift_on_an_upstream_no_model_routes_is_absent() {
    // Arrange -- `bed` is configured and routes `m`, but nothing routes this
    // upstream on it.
    let router = routed_router();
    let unrouted =
        crate::state_key::StateKey::parse("bed#not-a-routed-upstream").expect("the lane parses");
    let routed = target_on(&router, "bed");
    assert!(
        matches!(
            purge_on(&router, &routed, "fx-seed-only"),
            super::super::PurgeOutcome::SeedLift(_)
        ),
        "premise: the routed lane on the same entry lifts",
    );

    // Act
    let outcome = router.reserve_learned_capability_purge(&unrouted, &key("fx-seed-only"));

    // Assert
    assert!(matches!(outcome, super::super::PurgeOutcome::Absent));
    assert!(markers_on(&router).is_empty());
}

const MIXED_CASE_FLAG: &str = "Context-1M-2025-08-07";

fn unsupported_on_bed(flag: &str) -> Router {
    router(&format!(
        "{}[capability.overrides.bed]\nunsupported = [\"{}\"]\n",
        capability(true),
        key(flag),
    ))
}

#[test]
fn a_lowercase_override_withholds_a_mixed_case_client_flag_in_its_client_spelling() {
    // Arrange
    let router = unsupported_on_bed(&MIXED_CASE_FLAG.to_ascii_lowercase());
    let target = target_on(&router, "bed");

    // Act
    let out = withheld(&router, &target, &[MIXED_CASE_FLAG]);

    // Assert
    assert_eq!(out, vec![MIXED_CASE_FLAG.to_string()]);
}

#[test]
fn an_uppercase_override_withholds_the_lowercase_client_flag() {
    // Arrange
    let lowercase = MIXED_CASE_FLAG.to_ascii_lowercase();
    let router = unsupported_on_bed(&MIXED_CASE_FLAG.to_ascii_uppercase());
    let target = target_on(&router, "bed");

    // Act
    let out = withheld(&router, &target, &[lowercase.as_str()]);

    // Assert
    assert_eq!(out, vec![lowercase]);
}

#[tokio::test]
async fn without_an_override_a_mixed_case_flag_is_forwarded_as_sent() {
    // Arrange
    let (router, provider) = dispatch_router(true);

    // Act
    Box::pin(router.complete(betas(&[MIXED_CASE_FLAG])))
        .await
        .expect("complete succeeds");

    // Assert
    let seen = provider.seen.lock();
    assert_eq!(seen.len(), 1);
    assert!(seen[0].routectl_internal.withheld_betas.is_empty());
    // The fixture's `header_extras` pin is unioned after the client's flag.
    assert_eq!(
        seen[0].anthropic_beta,
        vec![MIXED_CASE_FLAG.to_string(), "fx-pinned".to_string()]
    );
}

// --- the withheld set as the precedence seam decides it ---

/// One Converse entry `cv` whose floor pins [`CONVERSE_FLOOR`], appended to
/// the fixture config so a row can reach the representability tier.
const CONVERSE_ENTRY: &str = "[providers.cv]\n\
                              format = \"bedrock-converse\"\n\
                              cloud = { name = \"aws\", region = \"us-east-1\" }\n\
                              credential = \"aws://chain\"\n\
                              auth = \"aws-sigv4\"\n\
                              header_extras = { \"anthropic-beta\" = \"fx-converse-floor\" }\n";
const CONVERSE_FLOOR: &str = "fx-converse-floor";
const NON_CLAUDE: &str = "us.amazon.nova-2-lite-v1:0";

fn target_for(router: &Router, provider_name: &str, upstream: &str) -> DispatchTarget {
    let provider: Arc<dyn Provider> = RecordingProvider::new();
    let model = ResolvedModel::new("m", provider_name, provider, upstream);
    router
        .expand_chain_to_targets(vec![Arc::new(model)], None)
        .pop()
        .expect("a non-seat model expands to one target")
}

/// The withheld set and the admissions one claiming pass yields.
fn withheld_and_admissions(
    router: &Router,
    target: &DispatchTarget,
    entry: &str,
) -> (Vec<String>, usize) {
    let mut admissions = Vec::new();
    let out = router.withheld_betas_for_target(
        target,
        &betas(&[entry]),
        ProbeClaim::Claim,
        &mut admissions,
        Instant::now(),
    );
    (out, admissions.len())
}

#[test]
fn each_tier_decides_its_beta_cell_through_the_seam() {
    // Arrange -- one flag per row. The router's seed names only the seed rows'
    // flags, so the pinned row's acting negative is the one tier it beats.
    let mut router = router(&format!(
        "{}[capability.overrides.bed]\nunsupported = [\"beta:fx-override-off\"]\n",
        capability(true),
    ));
    router.set_beta_seed_for_tests(&["fx-seed-only", "fx-seed-cleared"]);
    let target = target_on(&router, "bed");
    plant_acting_negative(&router, &target, "fx-pinned");
    seed_positive(&router, &target, "fx-override-off");
    seed_lapsed_negative(&router, &target, "fx-lapsed");
    seed_lapsed_negative(&router, &target, "fx-lapsed-piece");
    mark_seed_cleared(&router, &target, "fx-seed-cleared");
    // (name, client entry, withheld, admissions)
    let rows: &[(&str, &str, bool, usize)] = &[
        (
            "a pinned flag with an acting learned negative is sent",
            "fx-pinned",
            false,
            0,
        ),
        (
            "a route-away override withholds over a learned positive",
            "fx-override-off",
            true,
            0,
        ),
        (
            "a lapsed negative whose slot is claimed is sent with one admission",
            "fx-lapsed",
            false,
            1,
        ),
        (
            "a lapsed negative on a multi-flag entry forgoes its slot and withholds",
            "fx-unknown,fx-lapsed-piece",
            true,
            0,
        ),
        ("the seed alone withholds", "fx-seed-only", true, 0),
        ("a cleared seed is sent", "fx-seed-cleared", false, 0),
    ];

    for (name, entry, want_withheld, want_admissions) in rows {
        // Act
        let (out, admissions) = withheld_and_admissions(&router, &target, entry);

        // Assert
        let want: Vec<String> = if *want_withheld {
            vec![(*entry).to_string()]
        } else {
            Vec::new()
        };
        assert_eq!(out, want, "{name}: withheld");
        assert_eq!(admissions, *want_admissions, "{name}: admissions");
    }
}

/// How a parity row's cell is seeded before the pass.
#[derive(Clone, Copy, Debug)]
enum CellSeed {
    Nothing,
    Acting,
    Lapsed,
    Verified,
    Uncorroborated,
    AdvisoryLiveF3,
    SeedCleared,
    ActingOverClearedSeed,
}

fn seed_cell(router: &Router, target: &DispatchTarget, flag: &str, seed: CellSeed) {
    let observe = |tier, phase| {
        router.learned_capabilities.observe(
            crate::learned_capability::LearnKey {
                state_key: &lane_of(target),
                feature_key_raw: &key(flag),
                provider_kind: BEDROCK,
            },
            crate::learned_capability::NegativeEvidence {
                tier,
                phase,
                source: EvidenceSource::Live,
                evidence_class: None,
            },
            Instant::now(),
        );
    };
    match seed {
        CellSeed::Nothing => {}
        CellSeed::Acting => plant_acting_negative(router, target, flag),
        CellSeed::Lapsed => seed_lapsed_negative(router, target, flag),
        CellSeed::Verified => seed_positive(router, target, flag),
        CellSeed::Uncorroborated => observe(SignalTier::Inferred, FailurePhase::F1),
        CellSeed::AdvisoryLiveF3 => observe(SignalTier::SelfIdentifying, FailurePhase::F3),
        CellSeed::SeedCleared => mark_seed_cleared(router, target, flag),
        CellSeed::ActingOverClearedSeed => {
            mark_seed_cleared(router, target, flag);
            plant_acting_negative(router, target, flag);
        }
    }
}

/// The seam's resolution of one cell from inputs gathered here off the
/// config and registry snapshots (the dispatch pass gathers its own), in
/// display mode.
fn displayed_resolution(
    router: &Router,
    target: &DispatchTarget,
    flag: &str,
) -> crate::capability_precedence::Resolution {
    use crate::capability_precedence::{CellContext, DisplayInputs, LearnedInput};
    let key = key(flag);
    let lane = lane_of(target);
    let now = Instant::now();
    let config = &router.config;
    let learned = router
        .learned_capability_snapshot()
        .iter()
        .find(|entry| entry.state_key == lane && entry.feature_key == key)
        .and_then(|entry| LearnedInput::from_entry(entry, now));
    let seed = crate::beta_seed::seed_state_for_key(
        crate::beta_capability::BetaSeedScope::new(BEDROCK, FIXTURE_SEED),
        BEDROCK,
        &key,
        || {
            router
                .learned_seed_clear_snapshot()
                .iter()
                .any(|marker| marker.state_key == lane && marker.feature_key == key)
        },
    );
    crate::capability_precedence::resolve_display(DisplayInputs {
        pinned: crate::capability_precedence::operator_pins_capability(
            config,
            &target.provider_name,
            &target.model.header_extras,
            &key,
        ),
        override_verdict: router.override_registry.resolve(
            &target.provider_name,
            target.nickname.as_deref().unwrap_or(""),
            &key,
            BEDROCK,
        ),
        learned,
        refusal_answer: None,
        seed,
        ctx: CellContext::for_lane(config, &target.provider_name, &target.upstream, &key),
    })
}

/// The claiming dispatch pass is the inference surface's; a token count
/// forgoes the slot, which a snapshot cannot see, so it has no row here.
#[test]
fn the_withheld_set_equals_the_display_resolution_of_the_same_inputs() {
    use crate::capability_precedence::{Layer, Wire};
    let bed = ("bed", "anthropic.claude-test-v1:0");
    let cv = ("cv", NON_CLAUDE);
    let route_away = "[capability.overrides.bed]\nunsupported = [\"beta:fx-learned-pos\"]\n";
    let forced = "[capability.overrides.bed]\n\
                  force_supported = [\"beta:fx-unknown\", \"beta:fx-seed-only\"]\n";
    // (name, extra config, kill switch on, lane, flag, cell seed, deciding tier)
    let rows = [
        (
            "no tier speaks",
            "",
            true,
            bed,
            "fx-unknown",
            CellSeed::Nothing,
            None,
        ),
        (
            "the seed withholds",
            "",
            true,
            bed,
            "fx-seed-only",
            CellSeed::Nothing,
            Some(Layer::Seed),
        ),
        (
            "a cleared seed sends",
            "",
            true,
            bed,
            "fx-seed-only",
            CellSeed::SeedCleared,
            Some(Layer::Seed),
        ),
        (
            "an acting negative withholds",
            "",
            true,
            bed,
            "fx-unknown",
            CellSeed::Acting,
            Some(Layer::Learned),
        ),
        (
            "an acting negative withholds over a cleared seed",
            "",
            true,
            bed,
            "fx-seed-only",
            CellSeed::ActingOverClearedSeed,
            Some(Layer::Learned),
        ),
        (
            "a verified positive sends over the seed",
            "",
            true,
            bed,
            "fx-seed-only",
            CellSeed::Verified,
            Some(Layer::Learned),
        ),
        (
            "a lapsed negative re-probes over the seed",
            "",
            true,
            bed,
            "fx-seed-only",
            CellSeed::Lapsed,
            Some(Layer::Learned),
        ),
        (
            "an uncorroborated negative falls to the seed",
            "",
            true,
            bed,
            "fx-seed-only",
            CellSeed::Uncorroborated,
            Some(Layer::Seed),
        ),
        (
            "an advisory live F3 negative falls to the seed",
            "",
            true,
            bed,
            "fx-seed-only",
            CellSeed::AdvisoryLiveF3,
            Some(Layer::Seed),
        ),
        (
            "the kill switch off silences the learned tier, not the seed",
            "",
            false,
            bed,
            "fx-seed-only",
            CellSeed::Verified,
            Some(Layer::Seed),
        ),
        (
            "a pinned flag sends over an acting negative",
            "",
            true,
            bed,
            "fx-pinned",
            CellSeed::Acting,
            Some(Layer::Pin),
        ),
        (
            "a route-away override withholds over a positive",
            route_away,
            true,
            bed,
            "fx-learned-pos",
            CellSeed::Verified,
            Some(Layer::Override),
        ),
        (
            "force_supported sends over an acting negative",
            forced,
            true,
            bed,
            "fx-unknown",
            CellSeed::Acting,
            Some(Layer::Override),
        ),
        (
            "force_supported sends over the seed",
            forced,
            true,
            bed,
            "fx-seed-only",
            CellSeed::Nothing,
            Some(Layer::Override),
        ),
        (
            "a non-Claude Converse lane cannot carry the flag",
            "",
            true,
            cv,
            "fx-unknown",
            CellSeed::Verified,
            Some(Layer::Representability),
        ),
        (
            "a pinned flag rides a non-Claude Converse lane",
            "",
            true,
            cv,
            CONVERSE_FLOOR,
            CellSeed::Acting,
            Some(Layer::Pin),
        ),
    ];
    for (name, extra, enabled, (provider_name, upstream), flag, seed, want_layer) in rows {
        // Arrange
        let router = router(&format!("{}{CONVERSE_ENTRY}{extra}", capability(enabled)));
        let target = target_for(&router, provider_name, upstream);
        seed_cell(&router, &target, flag, seed);
        let expected = displayed_resolution(&router, &target, flag);
        assert_eq!(expected.layer(), want_layer, "{name}: the row's tier");
        if want_layer.is_none() {
            assert_eq!(
                expected.as_str(),
                crate::capability_precedence::ACTION_NONE,
                "{name}: no tier, no action"
            );
        }

        // Act
        let (out, admissions) = withheld_and_admissions(&router, &target, flag);

        // Assert
        let want: Vec<String> = if expected.wire() == Wire::Send {
            Vec::new()
        } else {
            vec![flag.to_string()]
        };
        assert_eq!(out, want, "{name}: wire");
        assert_eq!(
            admissions,
            usize::from(expected.reprobe()),
            "{name}: re-probe"
        );
    }
}

/// A replayed refusal of a seeded flag reads the same whether or not the clock
/// can hold its time: an expired one is re-probed past the seed, and one
/// inferred signal leaves the flag to the seed.
#[test]
fn an_expired_seeded_refusal_reads_the_same_when_the_clock_began_after_it() {
    let aged = Instant::now()
        .checked_sub(std::time::Duration::from_hours(1000))
        .expect("the clock reaches back this far");
    for (tier, want_withheld, want_admissions) in [
        (SignalTier::SelfIdentifying, 0, 1),
        (SignalTier::Inferred, 1, 0),
    ] {
        for lead in [std::time::Duration::ZERO, std::time::Duration::MAX] {
            let router = router(&capability(true));
            let target = target_on(&router, "bed");
            router.learned_capabilities.observe(
                crate::learned_capability::LearnKey {
                    state_key: &lane_of(&target),
                    feature_key_raw: &key("fx-seed-only"),
                    provider_kind: BEDROCK,
                },
                crate::learned_capability::NegativeEvidence {
                    tier,
                    phase: FailurePhase::F1,
                    source: EvidenceSource::Live,
                    evidence_class: None,
                },
                aged,
            );
            router.learned_capabilities.settle_replayed_times(lead);
            let mut admissions = Vec::new();

            let out = router.withheld_betas_for_target(
                &target,
                &betas(&["fx-seed-only"]),
                ProbeClaim::Claim,
                &mut admissions,
                Instant::now(),
            );

            assert_eq!(
                (out.len(), admissions.len()),
                (want_withheld, want_admissions),
                "{tier:?}, lead {lead:?}",
            );
        }
    }
}
