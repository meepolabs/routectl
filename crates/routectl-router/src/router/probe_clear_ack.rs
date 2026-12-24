//! The router side of the probe-clear acknowledgement: one trait the
//! accounting owner implements, and the optional installation the Router holds.
//!
//! # Why a clear waits for the ledger
//!
//! A re-check probe that sees the upstream accept a field the lane holds a
//! negative on has disproved that negative. Removing it only in memory would
//! not survive a restart: the next boot's replay finds the negative in the
//! ledger and restores it, so the lane goes back to stripping a field it
//! accepts. The removal therefore happens only once the `cleared` row
//! describing it is durable, and until then the negative stays acting and the
//! probe job stays retryable.
//!
//! # Why a trait rather than a dependency
//!
//! The ledger writer lives in a crate this one must not depend on, so the
//! contract is declared here, in the crate that consumes it, and the
//! writer-owning crate implements it -- the same shape as
//! [`super::CapabilityPersistenceHealth`].
//!
//! # Fail safe by construction
//!
//! The installation is an `Option`, absent in everything `Router::new` builds.
//! An absent installation reads as NOT DURABLE, so a build path that never
//! installs one leaves every disproved negative acting rather than clearing it
//! in memory only.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use routectl_core::capability::{FailurePhase, SignalTier};

use super::{CapabilityClearedEvent, Router};
use crate::field_verdict::FieldVerdictKey;
use crate::field_verdict_value::VerdictValue;
use crate::learned_capability::{FieldVerdictPresence, LearningAdmission, LearningClosed};

/// The wait for an admitted clear's durability: resolves `true` only once the
/// `cleared` row is on disk.
pub(super) type ProbeClearDurability<'a> = Pin<Box<dyn Future<Output = bool> + Send + 'a>>;

/// A field negative a re-check probe re-confirmed: the upstream refused the
/// field again, so the resident negative was refreshed at its own incarnation.
#[derive(Debug, Clone)]
pub struct FieldRecheckRefusedEvent {
    /// The effective persistence generation of the refreshed negative.
    pub persistence_generation: u64,
    /// The incarnation of the refreshed negative, which a refresh keeps.
    pub incarnation: u64,
    /// Serialized learned lane (`provider_entry#upstream`) of the negative.
    pub state_key: String,
    /// The field-namespace capability key.
    pub capability_key: String,
    /// Stable provider-kind token of the lane.
    pub provider_kind: String,
    /// The tier of the refusal that refreshed it.
    pub signal_tier: SignalTier,
    /// The detection phase the negative was learned in.
    pub phase: FailurePhase,
    /// The value the negative applies, when its repair writes one. Replay
    /// retires a negative whose next row carries another value.
    pub value: Option<VerdictValue>,
}

/// Persists a probe-settled clear and reports whether it is durable.
///
/// `Send + Sync` so the Router can hold one behind an `Arc` and share it with
/// the probe worker.
#[async_trait::async_trait]
pub trait ProbeClearAcknowledgement: Send + Sync {
    /// Submit `cleared` for a durable write and report whether it landed.
    ///
    /// `false` is the SAFE answer: an implementation that cannot establish the
    /// row is on disk -- refused, superseded, failed, or never submitted --
    /// returns it, and the negative keeps acting. The caller bounds the wait
    /// with its own timeout, which also reads as `false`.
    async fn acknowledge_clear(&self, cleared: CapabilityClearedEvent) -> bool;

    /// Admit `cleared` to the writer and return the wait for its durability, or
    /// `None` when the writer did not take it, so nothing will be written.
    ///
    /// Called with the registry's guard held: the clear is decided at the
    /// moment the writer takes it, so a disable published afterwards cannot
    /// stop a row already queued, and one published before refuses the clear
    /// before anything is queued. An implementation therefore must not block,
    /// await, or call back into the router or its registry here, and the
    /// returned future must do its work only when polled; the caller polls it
    /// after releasing the guard.
    ///
    /// The default exists for compatibility only. It defers to
    /// [`Self::acknowledge_clear`] and does not make the writer's admission
    /// atomic with the decision: the row is submitted only when the returned
    /// future is first polled, after the guard is released. It is correct only
    /// while `acknowledge_clear` does no work before returning its future,
    /// which this trait cannot enforce. An implementation whose
    /// `acknowledge_clear` can do any work before returning its future must
    /// override this method with a synchronous admission that neither blocks
    /// nor re-enters the router or its registry.
    fn admit_clear(
        &self,
        cleared: CapabilityClearedEvent,
    ) -> Option<Pin<Box<dyn Future<Output = bool> + Send + '_>>> {
        Some(self.acknowledge_clear(cleared))
    }

    /// Hand the writer the row of a re-check the upstream refused, so a
    /// restart keeps the refreshed deadline. Best effort: nothing waits for the
    /// row, and without it a restart reads the deadline the rows before it give.
    ///
    /// Called with the registry's guard held, on the terms of
    /// [`Self::admit_clear`]: it must not block, await, or call back into the
    /// router or its registry. The default writes nothing.
    fn admit_refusal(&self, _refused: FieldRecheckRefusedEvent) {}
}

impl Router {
    /// Install the probe-clear acknowledgement, consuming and returning the
    /// Router.
    ///
    /// A consuming builder for the same reason as
    /// [`Self::with_capability_persistence_health`]: the installation belongs
    /// to boot, before publication. A second call replaces the installation.
    #[must_use]
    pub fn with_probe_clear_acknowledgement(
        mut self,
        acknowledgement: Arc<dyn ProbeClearAcknowledgement>,
    ) -> Self {
        self.probe_clear_ack = Some(acknowledgement);
        self
    }

    /// The installed acknowledgement, or `None` on a Router nobody installed
    /// one on. Crate-internal; exists for the carry-over to attach.
    pub(crate) const fn probe_clear_acknowledgement(
        &self,
    ) -> Option<&Arc<dyn ProbeClearAcknowledgement>> {
        self.probe_clear_ack.as_ref()
    }

    /// Decide `cleared` under `admission`: the learning lifetime check, the
    /// check that `key` is still resident at the incarnation `cleared` names,
    /// and the writer's admission of the row run under one registry guard.
    /// Nothing here awaits.
    ///
    /// Reports what is resident, plus the durability wait when the writer took
    /// the row. With no acknowledgement installed the writer takes nothing.
    pub(super) fn admit_probe_clear(
        &self,
        admission: LearningAdmission,
        key: &FieldVerdictKey,
        cleared: CapabilityClearedEvent,
    ) -> Result<(FieldVerdictPresence, Option<ProbeClearDurability<'_>>), LearningClosed> {
        let incarnation = cleared.incarnation;
        self.learned_capabilities.admit_field_verdict_clear(
            admission,
            key,
            incarnation,
            std::time::Instant::now(),
            || {
                self.probe_clear_ack
                    .as_ref()
                    .and_then(|acknowledgement| acknowledgement.admit_clear(cleared))
            },
        )
    }

    /// Await an admitted clear's durability, bounded by
    /// [`crate::probe_scheduler::PROBE_CLEAR_ACK_TIMEOUT`]. `false` on refusal
    /// and on expiry.
    pub(super) async fn await_probe_clear(durability: ProbeClearDurability<'_>) -> bool {
        tokio::time::timeout(crate::probe_scheduler::PROBE_CLEAR_ACK_TIMEOUT, durability)
            .await
            .unwrap_or(false)
    }
}
