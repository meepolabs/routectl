//! Settling a re-check probe: an accepted field clears its negative only once
//! the clear is acknowledged durable, and a rejection naming the same field
//! refreshes it.

use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use routectl_core::capability::{EvidenceSource, FailurePhase, SignalTier};
use routectl_core::{ChatRequest, ChatResponse, Error, Provider, Result, TokenCount};

use super::Router;
use super::field_repair::provisional;
use super::probe_test_support::{
    AckAnswer, BoxStreamAlias, FailingProvider, GROUNDED_PATH, OkProvider, RECHECK_PATH,
    RecordingClearAck, grounding_request, lane, remote_router,
};
use crate::field_verdict::FieldVerdictKey;
use crate::learned_capability::{GenerationOutcome, PurgePreparation};
use crate::probe_scheduler::{PROBE_BACKOFF_CEILING, PROBE_MAX_ATTEMPTS};

fn recheck_key() -> FieldVerdictKey {
    FieldVerdictKey::new(&lane("m1"), RECHECK_PATH, "anthropic-api").expect("identity")
}

fn ok_provider() -> Arc<OkProvider> {
    Arc::new(OkProvider {
        count_calls: AtomicUsize::new(0),
    })
}

fn is_acting(router: &Router) -> bool {
    router
        .field_verdicts()
        .is_negative_acting(&recheck_key(), Instant::now())
}

fn resident_incarnation(router: &Router) -> u64 {
    let key = recheck_key();
    router.learned_capabilities.resident_incarnation_for_tests(
        key.registry_key(),
        key.capability_key(),
        key.provider_kind(),
    )
}

/// The resident re-check row's `(observations, last_seen)`.
fn resident_row(router: &Router) -> (u32, Instant) {
    let key = recheck_key();
    router
        .learned_capabilities
        .snapshot()
        .into_iter()
        .find(|row| row.state_key == key.registry_key() && row.feature_key == key.capability_key())
        .map(|row| (row.observations, row.last_seen))
        .expect("the re-check negative is resident")
}

/// A router whose admitted request queued one re-check on `m1`.
async fn router_with_queued_recheck(provider: Arc<dyn Provider>) -> Router {
    let router = remote_router(provider);
    let _ = router.complete(grounding_request()).await;
    assert_eq!(
        router.probe_scheduler_snapshot().queued,
        1,
        "premise: queued"
    );
    router
}

#[tokio::test]
async fn an_acknowledged_clear_removes_the_negative_and_resolves_the_job() {
    let ack = RecordingClearAck::new(AckAnswer::Durable);
    let router = router_with_queued_recheck(ok_provider())
        .await
        .with_probe_clear_acknowledgement(ack.clone());
    let incarnation = resident_incarnation(&router);

    router.run_due_probes().await;

    assert!(!is_acting(&router), "the disproved negative is cleared");
    let snap = router.probe_scheduler_snapshot();
    assert_eq!(snap.resolved_total, 1);
    assert_eq!(snap.tombstoned, 1, "a resolved re-check is terminal");
    assert_eq!(snap.clear_persistence_failures_total, 0);
    let seen = ack.seen.lock();
    assert_eq!(seen.len(), 1, "exactly one clear submitted");
    assert_eq!(seen[0].capability_key, recheck_key().capability_key());
    assert_eq!(seen[0].state_key, recheck_key().registry_key());
    assert_eq!(
        seen[0].incarnation, incarnation,
        "the clear names the version the probe asked about"
    );
}

#[tokio::test]
async fn a_refused_clear_keeps_the_negative_acting_and_the_job_retryable() {
    let ack = RecordingClearAck::new(AckAnswer::Refused);
    let router = router_with_queued_recheck(ok_provider())
        .await
        .with_probe_clear_acknowledgement(ack.clone());

    router.run_due_probes().await;

    assert_eq!(ack.seen.lock().len(), 1, "the clear was submitted");
    assert_not_durable_outcome(&router);
}

#[tokio::test(start_paused = true)]
async fn an_unanswered_clear_times_out_and_keeps_the_job_retryable() {
    let ack = RecordingClearAck::new(AckAnswer::Silent);
    let router = router_with_queued_recheck(ok_provider())
        .await
        .with_probe_clear_acknowledgement(ack.clone());

    router.run_due_probes().await;

    assert_eq!(ack.seen.lock().len(), 1, "the clear was submitted");
    assert_not_durable_outcome(&router);
}

fn assert_not_durable_outcome(router: &Router) {
    assert!(is_acting(router), "an unacknowledged clear removes nothing");
    let snap = router.probe_scheduler_snapshot();
    assert_eq!(
        snap.resolved_total, 0,
        "not resolved without a durable clear"
    );
    assert_eq!(snap.tombstoned, 0, "no tombstone, so later traffic may ask");
    assert_eq!(snap.backing_off, 1, "the job stays retryable");
    assert_eq!(snap.clear_persistence_failures_total, 1);
}

#[tokio::test]
async fn with_no_acknowledgement_installed_a_recheck_is_never_resolved() {
    let router = router_with_queued_recheck(ok_provider()).await;

    router.run_due_probes().await;
    let mut later = Instant::now();
    for _ in 1..PROBE_MAX_ATTEMPTS {
        later += PROBE_BACKOFF_CEILING;
        let lease = router
            .lease_due_probe(later)
            .expect("a retryable job leases again after its backoff");
        router.execute_leased_probe_for_tests(lease).await;
    }

    assert!(
        is_acting(&router),
        "nothing may clear without a durable write"
    );
    let snap = router.probe_scheduler_snapshot();
    assert_eq!(snap.resolved_total, 0);
    assert_eq!(
        snap.clear_persistence_failures_total,
        u64::from(PROBE_MAX_ATTEMPTS)
    );
    assert_eq!(snap.abandoned_total, 1, "the attempt cap still bounds it");
}

/// A count provider that runs `hook` while the probe is in flight.
struct MidFlightProvider {
    hook: OnceLock<Box<dyn Fn() + Send + Sync>>,
}

#[async_trait::async_trait]
impl Provider for MidFlightProvider {
    fn id(&self) -> &'static str {
        "p1"
    }
    fn normalize_request(&self, _: &ChatRequest) -> Result<serde_json::Value> {
        Ok(serde_json::json!({}))
    }
    fn normalize_response(&self, _: serde_json::Value) -> Result<ChatResponse> {
        Err(Error::normalize_response("p1", "unused"))
    }
    async fn complete(&self, _: ChatRequest) -> Result<ChatResponse> {
        Ok(ChatResponse {
            model: "wire-model".to_string(),
            ..Default::default()
        })
    }
    async fn stream(&self, _: ChatRequest) -> Result<BoxStreamAlias> {
        Err(Error::upstream("p1", 500, "body"))
    }
    async fn count_tokens(&self, _: ChatRequest) -> Result<TokenCount> {
        if let Some(hook) = self.hook.get() {
            hook();
        }
        Ok(TokenCount {
            input_tokens: 5,
            extras: serde_json::Map::new(),
        })
    }
}

/// Purge the re-check negative through the registry's own reservation, then,
/// when `relearn`, learn it again as live traffic would.
fn purge_hook(
    registry: Arc<crate::learned_capability::LearnedCapabilityRegistry>,
    relearn: bool,
) -> Box<dyn Fn() + Send + Sync> {
    Box::new(move || {
        let key = recheck_key();
        let generation = registry.generation();
        let PurgePreparation::Reserved(lease) = registry.prepare_purge(
            generation,
            key.registry_key(),
            key.capability_key(),
            key.provider_kind(),
        ) else {
            panic!("premise: the negative is resident and purgeable");
        };
        assert!(registry.finalize_purge(lease));
        if relearn {
            let observed = registry.observe_field_verdict_in_generation(
                generation,
                &key,
                crate::learned_capability::NegativeEvidence {
                    tier: SignalTier::SelfIdentifying,
                    phase: FailurePhase::F1,
                    source: EvidenceSource::Live,
                    evidence_class: None,
                },
                Instant::now(),
            );
            assert!(matches!(observed, GenerationOutcome::Applied { .. }));
        }
    })
}

async fn run_with_mid_flight(relearn: bool) -> (Router, Arc<RecordingClearAck>, u64) {
    // `complete` succeeds: a failing admitted request would open the
    // threshold-one breaker and the probe would defer instead of dialing.
    let provider = Arc::new(MidFlightProvider {
        hook: OnceLock::new(),
    });
    let ack = RecordingClearAck::new(AckAnswer::Durable);
    let router = router_with_queued_recheck(provider.clone())
        .await
        .with_probe_clear_acknowledgement(ack.clone());
    let asked = resident_incarnation(&router);
    assert!(
        provider
            .hook
            .set(purge_hook(
                Arc::clone(&router.learned_capabilities),
                relearn
            ))
            .is_ok()
    );
    router.run_due_probes().await;
    (router, ack, asked)
}

#[tokio::test]
async fn a_negative_relearned_mid_flight_is_not_cleared() {
    let (router, ack, asked) = run_with_mid_flight(true).await;

    assert!(
        ack.seen.lock().is_empty(),
        "no clear for a superseded version"
    );
    assert!(is_acting(&router), "the relearned negative survives");
    assert_ne!(
        resident_incarnation(&router),
        asked,
        "premise: the relearn minted a new version"
    );
    assert_eq!(router.probe_scheduler_snapshot().resolved_total, 0);
}

#[tokio::test]
async fn a_negative_purged_mid_flight_emits_no_clear() {
    let (router, ack, _) = run_with_mid_flight(false).await;

    assert!(ack.seen.lock().is_empty(), "the purge already cleared it");
    assert!(!is_acting(&router));
    assert_eq!(router.probe_scheduler_snapshot().resolved_total, 1);
}

#[tokio::test]
async fn a_rejection_naming_the_rechecked_field_refreshes_the_negative() {
    let ack = RecordingClearAck::new(AckAnswer::Durable);
    let router = router_with_queued_recheck(Arc::new(FailingProvider {
        status: 400,
        calls: AtomicUsize::new(0),
        count_calls: AtomicUsize::new(0),
    }))
    .await
    .with_probe_clear_acknowledgement(ack.clone());
    let (observations, last_seen) = resident_row(&router);
    std::thread::sleep(std::time::Duration::from_millis(5));

    let _named = provisional::inject(RECHECK_PATH);
    router.run_due_probes().await;

    let (refreshed_observations, refreshed_last_seen) = resident_row(&router);
    assert!(refreshed_last_seen > last_seen, "last_seen advanced");
    assert_eq!(refreshed_observations, observations + 1);
    assert!(is_acting(&router));
    assert!(ack.seen.lock().is_empty(), "a rejection never clears");
    let refused = ack.refused.lock().clone();
    assert_eq!(refused.len(), 1, "one row handed over: {refused:?}");
    assert_eq!(
        (refused[0].incarnation, refused[0].phase),
        (resident_incarnation(&router), FailurePhase::F1),
        "the row describes the refreshed version",
    );
    let snap = router.probe_scheduler_snapshot();
    assert_eq!(snap.resolved_total, 0);
    assert_eq!(snap.free_exhausted_total, 1, "the step was spent");
}

#[tokio::test]
async fn a_rejection_naming_another_field_does_not_refresh_the_negative() {
    let router = router_with_queued_recheck(Arc::new(FailingProvider {
        status: 400,
        calls: AtomicUsize::new(0),
        count_calls: AtomicUsize::new(0),
    }))
    .await;
    let before = resident_row(&router);

    let _named = provisional::inject(GROUNDED_PATH);
    router.run_due_probes().await;

    assert_eq!(resident_row(&router), before, "the negative is untouched");
    let snap = router.probe_scheduler_snapshot();
    assert_eq!(snap.abandoned_probe_requests_total, 1);
    assert_eq!(snap.free_exhausted_total, 0);
}

/// An acknowledgement that relearns the negative while its write is pending,
/// then reports the write durable.
struct RelearningAck {
    relearn: Box<dyn Fn() + Send + Sync>,
}

#[async_trait::async_trait]
impl super::ProbeClearAcknowledgement for RelearningAck {
    async fn acknowledge_clear(&self, _: super::CapabilityClearedEvent) -> bool {
        (self.relearn)();
        true
    }
}

#[tokio::test]
async fn a_negative_relearned_while_its_clear_is_pending_survives_the_ack() {
    let router = router_with_queued_recheck(ok_provider()).await;
    let ack = Arc::new(RelearningAck {
        relearn: purge_hook(Arc::clone(&router.learned_capabilities), true),
    });
    let router = router.with_probe_clear_acknowledgement(ack);
    let asked = resident_incarnation(&router);

    router.run_due_probes().await;

    assert!(is_acting(&router), "the clear named the superseded version");
    assert_ne!(resident_incarnation(&router), asked, "premise: relearned");
    assert_eq!(router.probe_scheduler_snapshot().resolved_total, 0);
}

// ---- learning disabled while a re-check is out ---------------------------

/// A replacement for `previous` on the same config and lanes with learning at
/// `enabled`, carried over and published the way the reload coordinator
/// publishes one.
fn publish(previous: &Router, enabled: bool) -> Arc<Router> {
    let mut config = (*previous.config).clone();
    config.capability.enabled = enabled;
    let mut next = Router::new(Arc::new(config));
    next.install_resolved_models(previous.resolved_models.clone());
    next.carry_over_learned_from(previous);
    let next = Arc::new(next);
    let mut stored = None;
    next.publish_probe_incarnation_into(|published| stored = Some(published));
    stored.expect("the publication stores the router")
}

/// What is published while a leased re-check is out.
#[derive(Debug, Clone, Copy)]
enum WhileOut {
    Disable,
    DisableThenEnable,
    EnabledReload,
}

impl WhileOut {
    /// Publish this row's replacements; the last one is returned so the
    /// shared state outlives the call.
    fn publish(self, router: &Router) -> Arc<Router> {
        match self {
            Self::Disable => publish(router, false),
            Self::DisableThenEnable => publish(&publish(router, false), true),
            Self::EnabledReload => publish(router, true),
        }
    }
}

/// Lease the queued re-check, publish `around`, then run the leased probe.
async fn run_leased_across(router: &Router, around: WhileOut) -> Arc<Router> {
    let lease = router
        .lease_due_probe(Instant::now())
        .expect("premise: the queued re-check leases");
    let published = around.publish(router);
    router.execute_leased_probe_for_tests(lease).await;
    published
}

#[tokio::test]
async fn a_recheck_accepted_after_a_disable_admits_no_clear() {
    for around in [WhileOut::Disable, WhileOut::DisableThenEnable] {
        // Arrange
        let ack = RecordingClearAck::new(AckAnswer::Durable);
        let router = router_with_queued_recheck(ok_provider())
            .await
            .with_probe_clear_acknowledgement(ack.clone());

        // Act
        let _live = run_leased_across(&router, around).await;

        // Assert
        assert!(ack.seen.lock().is_empty(), "{around:?}: nothing admitted");
        assert!(is_acting(&router), "{around:?}: the negative stays");
        let snap = router.probe_scheduler_snapshot();
        assert_eq!(snap.resolved_total, 0, "{around:?}");
        assert_eq!(
            (snap.queued, snap.in_flight, snap.backing_off),
            (0, 0, 0),
            "{around:?}: the lease is released and nothing follows it",
        );
    }
}

#[tokio::test]
async fn a_recheck_accepted_across_an_enabled_reload_clears() {
    // Arrange
    let ack = RecordingClearAck::new(AckAnswer::Durable);
    let router = router_with_queued_recheck(ok_provider())
        .await
        .with_probe_clear_acknowledgement(ack.clone());

    // Act
    let _live = run_leased_across(&router, WhileOut::EnabledReload).await;

    // Assert
    assert_eq!(ack.seen.lock().len(), 1, "the clear was admitted");
    assert!(!is_acting(&router), "the disproved negative is cleared");
}

/// An acknowledgement whose writer takes the row at admission, while the
/// disable publication lands before the row is reported durable.
struct DisabledBeforeDurableAck {
    registry: Arc<crate::learned_capability::LearnedCapabilityRegistry>,
    admitted: AtomicUsize,
}

#[async_trait::async_trait]
impl super::ProbeClearAcknowledgement for DisabledBeforeDurableAck {
    async fn acknowledge_clear(&self, _: super::CapabilityClearedEvent) -> bool {
        unreachable!("the admission path is overridden")
    }

    fn admit_clear(
        &self,
        _: super::CapabilityClearedEvent,
    ) -> Option<std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send + '_>>> {
        self.admitted
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Some(Box::pin(async move {
            self.registry.close_learning_lifetime();
            true
        }))
    }
}

#[tokio::test]
async fn a_clear_admitted_before_a_disable_drains_its_removal() {
    // Arrange
    let router = router_with_queued_recheck(ok_provider()).await;
    let ack = Arc::new(DisabledBeforeDurableAck {
        registry: Arc::clone(&router.learned_capabilities),
        admitted: AtomicUsize::new(0),
    });
    let router = router.with_probe_clear_acknowledgement(ack.clone());
    let lifetime_before = router.learned_capabilities.learning_lifetime();

    // Act
    router.run_due_probes().await;

    // Assert
    assert_ne!(
        router.learned_capabilities.learning_lifetime(),
        lifetime_before,
        "premise: the lifetime closed between admission and durability",
    );
    assert_eq!(ack.admitted.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(!is_acting(&router), "the admitted clear drained to memory");
    assert_eq!(router.probe_scheduler_snapshot().resolved_total, 1);
}

/// The resident re-check row's `(observations, last_seen, expires_at)`.
fn resident_decay(router: &Router) -> (u32, Instant, Instant) {
    let key = recheck_key();
    router
        .learned_capabilities
        .snapshot()
        .into_iter()
        .find(|row| row.state_key == key.registry_key() && row.feature_key == key.capability_key())
        .map(|row| (row.observations, row.last_seen, row.expires_at))
        .expect("the re-check negative is resident")
}

#[tokio::test]
async fn a_reconfirmed_recheck_after_a_disable_refreshes_nothing() {
    for around in [WhileOut::Disable, WhileOut::DisableThenEnable] {
        // Arrange
        let ack = RecordingClearAck::new(AckAnswer::Durable);
        let router = router_with_queued_recheck(Arc::new(FailingProvider {
            status: 400,
            calls: AtomicUsize::new(0),
            count_calls: AtomicUsize::new(0),
        }))
        .await
        .with_probe_clear_acknowledgement(ack.clone());
        let before = resident_decay(&router);
        std::thread::sleep(std::time::Duration::from_millis(5));

        // Act
        let _named = provisional::inject(RECHECK_PATH);
        let _live = run_leased_across(&router, around).await;

        // Assert
        assert_eq!(resident_decay(&router), before, "{around:?}: untouched");
        assert!(ack.refused.lock().is_empty(), "{around:?}: no row");
        assert_eq!(
            router.probe_scheduler_snapshot().free_exhausted_total,
            0,
            "{around:?}: no step spent",
        );
    }
}

#[tokio::test]
async fn a_reconfirmed_recheck_across_an_enabled_reload_refreshes() {
    // Arrange
    let router = router_with_queued_recheck(Arc::new(FailingProvider {
        status: 400,
        calls: AtomicUsize::new(0),
        count_calls: AtomicUsize::new(0),
    }))
    .await;
    let (observations, _, expires_at) = resident_decay(&router);
    std::thread::sleep(std::time::Duration::from_millis(5));

    // Act
    let _named = provisional::inject(RECHECK_PATH);
    let _live = run_leased_across(&router, WhileOut::EnabledReload).await;

    // Assert
    let (refreshed, _, refreshed_expiry) = resident_decay(&router);
    assert_eq!(refreshed, observations + 1, "refreshed");
    assert!(refreshed_expiry > expires_at, "the decay was extended");
}

#[tokio::test]
async fn an_old_router_activation_after_a_disable_stays_retired_after_re_enable() {
    // Arrange
    let old = remote_router(ok_provider());
    let key = recheck_key();
    let validator = crate::probe_scheduler::ProbeValidator::CountTokens;
    assert_eq!(
        old.activate_probe_lane(&key, validator),
        crate::probe_scheduler::ProbeActivation::Queued,
        "premise: the unpublished router activates",
    );

    // Act
    let disabled = publish(&old, false);
    let after_disable = old.activate_probe_lane(&key, validator);
    let _reenabled = publish(&disabled, true);
    let after_re_enable = old.activate_probe_lane(&key, validator);

    // Assert
    let retired = crate::probe_scheduler::ProbeActivation::Retired;
    assert_eq!(after_disable, retired);
    assert_eq!(after_re_enable, retired);
}

/// An acknowledgement that implements only the durable wait, as one written
/// before admission was a separate step.
struct WaitOnlyAck {
    calls: AtomicUsize,
}

#[async_trait::async_trait]
impl super::ProbeClearAcknowledgement for WaitOnlyAck {
    async fn acknowledge_clear(&self, _: super::CapabilityClearedEvent) -> bool {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        true
    }
}

#[tokio::test]
async fn an_acknowledgement_without_its_own_admission_clears_as_before() {
    // Arrange
    let ack = Arc::new(WaitOnlyAck {
        calls: AtomicUsize::new(0),
    });
    let router = router_with_queued_recheck(ok_provider())
        .await
        .with_probe_clear_acknowledgement(ack.clone());

    // Act
    router.run_due_probes().await;

    // Assert
    assert_eq!(ack.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(!is_acting(&router), "the disproved negative is cleared");
    assert_eq!(router.probe_scheduler_snapshot().resolved_total, 1);
}

#[tokio::test]
async fn the_default_admission_submits_nothing_until_it_is_awaited() {
    // Arrange
    let ack = WaitOnlyAck {
        calls: AtomicUsize::new(0),
    };
    let cleared = super::CapabilityClearedEvent {
        persistence_generation: 1,
        incarnation: 1,
        state_key: "s".to_string(),
        capability_key: "c".to_string(),
        provider_kind: "k".to_string(),
    };

    // Act
    let durability =
        super::ProbeClearAcknowledgement::admit_clear(&ack, cleared).expect("the default admits");
    let before_poll = ack.calls.load(std::sync::atomic::Ordering::SeqCst);
    let durable = durability.await;

    // Assert
    assert_eq!(before_poll, 0, "nothing ran while the guard would be held");
    assert!(durable);
    assert_eq!(ack.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
}
