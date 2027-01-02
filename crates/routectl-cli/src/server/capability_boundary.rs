//! The capability replay boundary batch, and a test seam over the registry's
//! cut/settle protocol.
//!
//! In production, `boundary_batch` has one caller: the boot restatement of a
//! ledger whose newest tombstone carries another revision. Boot also writes a
//! bare tombstone, without this batch, when it fails closed on a missing or
//! unreadable ledger. A config reload never moves the boundary, because the
//! capability revision stamps are frozen and both routers report the same
//! ones; a provider entry that gets another address has its own cutoff row in
//! the usage database instead. `admit_capability_boundary` and
//! `AdmittedBoundary::settle` exist only under `cfg(test)`: they drive the public cut/settle protocol of
//! [`routectl_router::LearnedCapabilityRegistry`] end to end, against a real
//! writer, for tests that need a durable boundary taken over a live registry.
//!
//! # Why moving the boundary has to WRITE to preserve state
//!
//! The cold-boot replayer reads only rows appended after the newest
//! tombstone. So moving the boundary is not a neutral bookkeeping act: every
//! row before the new tombstone becomes invisible to every later boot,
//! whatever the replay predicate would have decided about it. Keeping the
//! entries in memory is a half-measure: they act for the rest of the
//! process's life and vanish at the next restart.
//!
//! The fix is to RE-APPEND them past the new boundary, as one batch:
//!
//! 1. the new tombstone, stamped the current revision, then
//! 2. a `cleared` row per seed-clear marker the caller passes, then
//! 3. a restatement of every surviving entry.
//!
//! The boot restatement passes the seed-clear markers its replay recorded; the
//! test seam below passes none.
//!
//! # Why the batch must be atomic and acknowledged
//!
//! The parts are one indivisible fact. A committed tombstone whose
//! restatements were dropped is strictly WORSE than writing nothing: it
//! evicts exactly the verdicts the batch existed to preserve. So the rows go
//! through one transaction
//! ([`routectl_usage::insert_capability_events_atomic`]), and the caller waits
//! for the acknowledgement before it installs anything on the strength of it.
//!
//! A restatement re-states an EXISTING fact, so each row is stamped from the
//! entry's own `last_seen`, never from the instant the batch is built:
//! stamping "now" would silently extend every wire-shape verdict's life on
//! every boundary, and a verdict could never lapse. For the same reason its
//! provider kind is the kind the entry was WRITTEN under, never the current
//! router's.

use routectl_router::{RecordedLearnedEntry, SeedClearMarker};
use routectl_usage::CapabilityEvent;

#[cfg(test)]
use std::sync::Arc;

#[cfg(test)]
use routectl_router::{LearnedCapabilityRegistry, Router};
#[cfg(test)]
use routectl_usage::{BatchCommit, BatchReceipt, UsageHandle};

/// The outcome of committing a boundary through the test seam.
///
/// `Failed` carries the underlying [`BatchCommit`] so the caller can log WHICH
/// way it failed (an unavailable writer, a full channel, a DB fault) without
/// re-deriving it. `Abandoned` is shutdown winning the race against the wait:
/// no verdict on the write, and deliberately nothing published.
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BoundaryOutcomeReport {
    /// The tombstone and every survivor restatement are durable, the
    /// generation advanced, and the entries the replacement config does not
    /// own were swept. The registry's settlement transition prunes nothing.
    Committed {
        /// Number of entries restated past the boundary.
        survivors: usize,
        /// The generation now active on the shared registry.
        generation: u64,
        /// The settlement's prune count, carried from the registry; always 0,
        /// since settlement only promotes the generation.
        pruned: usize,
    },
    /// Nothing durable was written; the caller must keep the previous router
    /// active rather than publish one whose verdicts a restart cannot see.
    Failed(BatchCommit),
    /// Shutdown fired while the admitted batch was still in flight. The rows
    /// may or may not commit, but nothing is published on the strength of them
    /// and the process must not resume serving.
    Abandoned,
}

/// The admitted half of a boundary: the batch is queued, the outcome pending.
///
/// Separating admission from the wait is what keeps the cut atomic without ever
/// holding the registry lock across SQLite. The snapshot and the submission
/// happen together under the registry guard; this value is what survives the
/// guard's release.
#[cfg(test)]
pub(crate) struct AdmittedBoundary {
    batch_receipt: BatchReceipt,
    registry: Arc<LearnedCapabilityRegistry>,
    /// Held so the deferred capability retune can be applied at publication --
    /// and only then.
    router: Arc<Router>,
    survivors: usize,
    receipt: routectl_router::BoundaryReceipt,
}

/// Take the boundary cut: snapshot the carried survivors and ADMIT
/// the atomic tombstone-plus-restatement batch, with observations excluded for
/// the duration.
///
/// `router` is the REPLACEMENT router, after `carry_over_learned_from` has
/// attached it to the shared registry -- so the survivors read here are exactly
/// the entries that must outlive the boundary.
///
/// Only the entries `router` owns are restated; the owner sweep of the rest is
/// deferred to a committed [`AdmittedBoundary::settle`], so a refused or
/// failed boundary leaves every entry in place.
///
/// Nothing is mutated on failure: the generation does not move and no entry is
/// pruned, so an admission refusal leaves the live state byte-identical.
#[cfg(test)]
pub(crate) fn admit_capability_boundary(
    usage: &UsageHandle,
    router: &Arc<Router>,
) -> Result<AdmittedBoundary, BatchCommit> {
    let catalog_version = router.catalog_version();
    let overlay_revision = router.overlay_revision();
    let registry = Arc::clone(router.learned_registry());

    let now_ms = super::ledger_reader::epoch_ms_now();

    // The registry DERIVES the generation this batch establishes, under its own
    // guard, and hands it to the closure. Computing it out here would race a
    // concurrent commit landing between the read and the cut.
    let cut = registry.with_boundary_cut(
        |survivors, pending_generation| {
            let owned: Vec<RecordedLearnedEntry> = survivors
                .iter()
                .filter(|survivor| router.owns_learned_entry(survivor))
                .cloned()
                .map(|survivor| router.with_restated_value(survivor))
                .collect();
            // Unreachable while the revision stamps are frozen: no reload moves
            // the boundary. Not a model for seed-clear handling; the boot
            // restatement carries seed-clear markers.
            let batch = boundary_batch(
                &owned,
                &[],
                (std::time::Instant::now(), now_ms),
                catalog_version,
                overlay_revision,
            );
            // Admission only -- non-blocking, so no lock is held across I/O. The
            // registry installs the pending generation itself, inside this same
            // ordered acquisition, when the admission below reports success.
            let admitted = usage.admit_capability_batch(batch, pending_generation);
            (admitted, owned.len())
        },
        |(admitted, _survivors)| admitted.is_ok(),
    );
    // Exactly one boundary may be in flight, and the counter must be able to
    // advance. Both refusals happen before any batch is queued, so the registry is
    // byte-identical and the caller simply keeps the previous router.
    let ((admitted, survivors), boundary_receipt) = match cut {
        routectl_router::BoundaryCut::Taken { outcome, receipt } => (outcome, receipt),
        routectl_router::BoundaryCut::Busy { in_flight } => {
            tracing::error!(
                in_flight_generation = in_flight,
                "capability replay boundary NOT admitted; keeping the previous router"
            );
            return Err(BatchCommit::Unavailable);
        }
        routectl_router::BoundaryCut::Exhausted => {
            tracing::error!("capability replay boundary NOT admitted; keeping the previous router");
            return Err(BatchCommit::Unavailable);
        }
        routectl_router::BoundaryCut::Rejected {
            outcome: (admitted, _),
        } => {
            let failure = match admitted {
                Err(e) => e,
                Ok(_) => unreachable!("Rejected implies the admitted callback returned false"),
            };
            tracing::error!(
                "capability replay boundary batch not queued; keeping the previous router"
            );
            return Err(failure);
        }
    };

    match admitted {
        Ok(batch_receipt) => Ok(AdmittedBoundary {
            batch_receipt,
            registry,
            router: Arc::clone(router),
            survivors,
            receipt: boundary_receipt,
        }),
        Err(failure) => {
            tracing::error!(
                catalog_version,
                overlay_revision,
                pending_survivors = survivors,
                reason = ?failure,
                "capability replay boundary NOT admitted; keeping the previous router"
            );
            Err(failure)
        }
    }
}

/// The atomic boundary batch: one tombstone stamped `catalog_version` /
/// `overlay_revision`, then a `cleared` row per marker in `seed_clears`, then a
/// restatement of every entry in `survivors`.
///
/// The clears come first so replay records each marker before any entry row
/// lands: a `cleared` row replayed after an entry's restatement would remove
/// that entry.
///
/// The single owner of how a surviving verdict is re-appended past a new
/// boundary, for every caller that moves one. `now` and `now_ms` are one
/// present on the two clocks, `now` on the clock the survivors' instants are
/// on; each restated row is stamped from its entry's own age at that present,
/// and with the provider kind the entry recorded. A survivor's `value` is persisted in the same encoding the live
/// write uses; the caller fills it only for a field verdict whose repair row
/// writes one, so every other row restates with no token.
pub(crate) fn boundary_batch(
    survivors: &[RecordedLearnedEntry],
    seed_clears: &[SeedClearMarker],
    (now, now_ms): (std::time::Instant, i64),
    catalog_version: u32,
    overlay_revision: u64,
) -> Vec<CapabilityEvent> {
    let signed_catalog = i64::from(catalog_version);
    let signed_overlay = i64::try_from(overlay_revision).unwrap_or(i64::MAX);
    let mut batch = Vec::with_capacity(survivors.len() + seed_clears.len() + 1);
    batch.push(CapabilityEvent::tombstone(
        now_ms,
        signed_catalog,
        signed_overlay,
    ));
    batch.extend(seed_clears.iter().map(|marker| {
        CapabilityEvent {
            ts: now_ms,
            lane_key: marker.state_key.clone(),
            capability: marker.feature_key.clone(),
            verdict: "cleared".to_string(),
            phase: String::new(),
            source: routectl_core::capability::EvidenceSource::Live
                .as_str()
                .to_string(),
            tier: String::new(),
            evidence_class: None,
            upstream_token: None,
            catalog_version: signed_catalog,
            overlay_revision: signed_overlay,
            provider_kind: crate::handlers::usage_capture::persisted_provider_kind(
                &marker.provider_kind,
            ),
            vocab_version: Some(routectl_router::CURRENT_VOCAB_VERSION),
        }
    }));
    for recorded in survivors {
        let survivor = &recorded.entry;
        let provider_kind =
            crate::handlers::usage_capture::persisted_provider_kind(&recorded.provider_kind);
        let value_token = survivor
            .value
            .as_ref()
            .map(routectl_router::VerdictValue::encode);
        // An INFERRED negative acts only once corroborated, and its
        // corroborating observation must arrive INSIDE the inferred
        // window -- a later one RESETS the entry to a fresh pending
        // observation instead. That makes the row timestamps
        // load-bearing:
        //
        //  - 1 observation (pending): one row at `last_seen`.
        //  - exactly 2 (corroborated): rows at `first_seen` and
        //    `last_seen`, which are inside the window by construction,
        //    since that is how the entry became corroborated.
        //  - more than 2 (corroborated, then reconfirmed later):
        //    `last_seen` may be far past the window, so a
        //    first_seen/last_seen pair replays the second row as TOO LATE
        //    and resets the entry to pending -- resident but silently not
        //    acting. Corroborate at `first_seen` TWICE so that pair lands
        //    inside the window, then reconfirm at `last_seen`, which an
        //    already-acting entry accepts.
        //
        // Bounded at three either way: replay only needs to cross the
        // acts-or-not threshold and land the current decay stamp, so no
        // further history is emitted.
        let inferred = matches!(
            survivor.signal_tier,
            routectl_core::capability::SignalTier::Inferred
        );
        let observed_at: &[std::time::Instant] = if !inferred || survivor.observations < 2 {
            &[survivor.last_seen]
        } else if survivor.observations == 2 {
            &[survivor.first_seen, survivor.last_seen]
        } else {
            &[survivor.first_seen, survivor.first_seen, survivor.last_seen]
        };
        for &observed in observed_at {
            batch.push(CapabilityEvent {
                // Stamped from the entry's own age, not from this reload: a
                // restatement must not reset the decay clock.
                ts: now_ms.saturating_sub(
                    i64::try_from(now.saturating_duration_since(observed).as_millis())
                        .unwrap_or(i64::MAX),
                ),
                lane_key: survivor.state_key.clone(),
                capability: survivor.feature_key.clone(),
                verdict: survivor.verdict.as_str().to_string(),
                phase: survivor.phase.as_str().to_string(),
                source: survivor.source.as_str().to_string(),
                tier: survivor.signal_tier.as_str().to_string(),
                // Carried verbatim: the rebuild fails closed on a `verified` /
                // `suspect` row without a recognized class, so omitting it
                // would make the next boot skip the row and evict the verdict.
                evidence_class: survivor.evidence_class.clone(),
                // Without it a restated rewrite replays as a verdict with no
                // value, which pre-flight refuses to apply until relearned.
                upstream_token: value_token.clone(),
                // Stamped truthfully with the POST-reload revision: the row is
                // appended now, under this revision. The read side decides
                // relevance per key class; no sentinel stamp is involved.
                catalog_version: signed_catalog,
                overlay_revision: signed_overlay,
                provider_kind: provider_kind.clone(),
                // A restatement is a fresh row in today's vocabulary: stamping
                // it legacy would have the next boot skip the very verdict the
                // boundary exists to preserve.
                vocab_version: Some(routectl_router::CURRENT_VOCAB_VERSION),
            });
        }
    }
    batch
}

#[cfg(test)]
impl AdmittedBoundary {
    /// Commit only this boundary's registry transition, for tests that need a
    /// boundary to SETTLE mid-request (the race the purge retry exists for),
    /// without the writer wait [`Self::settle`] performs.
    pub(crate) fn commit_for_tests(&self) {
        let _ = self.registry.commit_boundary_transition(&self.receipt);
    }

    /// The generation this boundary will establish if it commits. Field
    /// observations made after admission are stamped with it, so their events
    /// sort after the boundary rather than being rejected by it.
    pub(super) const fn pending_generation(&self) -> u64 {
        self.receipt.generation()
    }

    /// Await the writer's definitive outcome, then -- only on commit -- promote
    /// the pending generation, apply the deferred retune and sweep the entries
    /// the router does not own. The registry's settlement transition prunes
    /// nothing, so the result reports `pruned: 0`.
    ///
    /// `shutdown` is selected against the wait: if it fires first the receipt is
    /// dropped, nothing is published, and the caller must not resume serving.
    /// The registry lock is NOT held here; the cut released it before this ran.
    pub(super) async fn settle(
        self,
        shutdown: &mut tokio::sync::watch::Receiver<()>,
    ) -> BoundaryOutcomeReport {
        let receipt = self.receipt;
        let registry = self.registry.clone();
        let router = self.router;
        let survivors = self.survivors;
        let outcome = tokio::select! {
            outcome = self.batch_receipt.await_outcome() => outcome,
            _ = shutdown.changed() => {
                let _ = registry.rollback_pending_generation(&receipt);
                tracing::warn!(
                    pending_survivors = survivors,
                    "shutdown during a capability boundary write; publishing nothing"
                );
                return BoundaryOutcomeReport::Abandoned;
            }
        };

        match outcome {
            BatchCommit::Committed { .. } => {
                // Promotes the pending generation, so the events stamped with it
                // remain valid. Nothing is pruned here: `pruned` is always 0.
                let routectl_router::BoundarySettlement::Applied { generation, pruned } =
                    self.registry.commit_boundary_transition(&self.receipt)
                else {
                    // The receipt no longer matches: another settlement already
                    // took this boundary. Publish nothing.
                    tracing::error!(
                        expected_generation = receipt.generation(),
                        "capability replay boundary NOT committed; keeping the previous router"
                    );
                    return BoundaryOutcomeReport::Failed(BatchCommit::Unavailable);
                };
                // Publication: only now does the reload's capability tuning
                // apply, and only now are the entries the replacement config
                // does not own removed. A failed or abandoned boundary leaves the
                // previous Router live, and it must keep the settings it was
                // serving under and the entries it still owns.
                router.apply_capability_tuning();
                router.sweep_unowned_learned_entries();
                tracing::info!(
                    generation,
                    pruned_catalog_scoped = pruned,
                    restated_survivors = survivors,
                    "capability replay boundary committed; catalog-independent verdicts restated"
                );
                BoundaryOutcomeReport::Committed {
                    survivors: self.survivors,
                    generation,
                    pruned,
                }
            }
            failure => {
                // Nothing is promoted, nothing pruned, nothing retuned: the
                // boundary was never recorded, so the live state must read
                // exactly as it did before admission.
                let _ = registry.rollback_pending_generation(&receipt);
                tracing::error!(
                    pending_survivors = survivors,
                    reason = ?failure,
                    "capability replay boundary NOT committed; keeping the previous router"
                );
                BoundaryOutcomeReport::Failed(failure)
            }
        }
    }
}

#[cfg(test)]
#[path = "capability_boundary_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "capability_mixed_evidence_restart_tests.rs"]
mod mixed_evidence_restart_tests;

/// The SPANNING canary proof: real Router dispatch at full cadence, the canary's
/// own settlement, the production drain to a real writer, and the restart that
/// proves the clear was durable.
///
/// Its own sidecar rather than part of the boundary tests above, and declared here
/// because this is the module whose drain-plus-restart seam it extends. Those tests
/// drive the real drain with a HAND-BUILT cleared event; the whole point of this one
/// is that the event comes from a real canary, so the two cannot share a fixture.
#[cfg(test)]
#[path = "canary_span_tests.rs"]
mod canary_span_tests;

/// A rewrite verdict's value across the boot and reload boundaries, through to
/// the pre-flight rewrite after a restart. Its own sidecar because it needs a
/// dispatching seat the tests above do not carry.
#[cfg(test)]
#[path = "restated_value_boundary_tests.rs"]
mod restated_value_boundary_tests;
