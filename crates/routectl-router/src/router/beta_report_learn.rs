//! Learning from the beta flags the engine's beta repair withheld.
//!
//! When the upstream rejects client `anthropic-beta` flags by name, the
//! learning engine re-sends the attempt withholding exactly those flags. If
//! that repaired attempt succeeds, the upstream still refused the flags on
//! this lane, so the router mints a `beta:<flag>` negative for each through
//! the same probe-settle and mint path a 400 rejection takes.
//!
//! The converse is evidence too. A target admitted to re-probe a lapsed beta
//! negative sent that flag; if the attempt succeeded and the repair did not
//! withhold it, the upstream accepted it, and the router records a verified
//! positive. A plain clear would not do: the flag's cell would fall back to
//! the shipped seed, which withholds it again, so live acceptance could never
//! override the seed.

use std::collections::HashSet;
use std::time::Instant;

use routectl_core::capability::{BETA_ACCEPTED, EvidenceSource, FailurePhase, SignalTier};
use routectl_core::{BetaAssemblyReport, ChatRequest};

use super::capability_learn::{LearnDedupeKey, LearnedMint, ProbeRejection};
use super::capability_observe::{CapabilityObserveEvent, UntranslatedCapabilities};
use super::runtime_gate::ProbeAdmission;
use super::{DispatchMeta, DispatchTarget, LearnedProbeGuard, Router};
use crate::beta_capability::beta_capability_key;
use crate::capability_detect::ObservationDirection;
use crate::learned_capability::{GenerationOutcome, PositiveOutcome};

/// The status recorded on a beta negative's learn event: the upstream named
/// the flag in a 400 before the repaired attempt succeeded.
const BETA_REJECTION_STATUS: u16 = 400;

/// Install a fresh, empty beta assembly slot on the request about to go
/// upstream and return the handle the router reads after the call.
///
/// Called once per provider call on every walk, whether or not the attempt
/// carries a captured ingress body: clones share one slot, so a slot reused
/// across calls would let an earlier attempt's sets stand in for a later
/// attempt that assembled nothing.
pub(super) fn install_beta_assembly(attempt_req: &mut ChatRequest) -> BetaAssemblyReport {
    let report = BetaAssemblyReport::default();
    attempt_req.routectl_internal.beta_assembly = Some(report.clone());
    report
}

impl Router {
    /// Settle a successful attempt, in three steps: every flag the beta repair
    /// withheld (`repaired`), as a rejection; then every held beta re-probe it
    /// did not withhold, as a verified positive; then the remaining held
    /// re-probes as successes, except any whose capability the attempt's
    /// egress withheld (`untranslated`): that 2xx never tested it, so its
    /// admission stays held and the negative stands.
    ///
    /// The order is load-bearing. A repaired flag was rejected even though the
    /// attempt succeeded; settled after the success, an admitted re-probe for
    /// that flag would clear the very negative the upstream just re-confirmed.
    /// An unrepaired beta re-probe must leave the held set before the success
    /// settlement, which would otherwise clear it.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn settle_attempt_success(
        &self,
        repaired: &[String],
        untranslated: &UntranslatedCapabilities,
        target: &DispatchTarget,
        req: &ChatRequest,
        dedupe: &mut HashSet<LearnDedupeKey>,
        meta: &mut DispatchMeta,
        probe_guard: &mut LearnedProbeGuard,
    ) {
        self.learn_repaired_betas(repaired, target, req, dedupe, meta, probe_guard);
        let repaired_keys: Vec<String> = repaired
            .iter()
            .filter_map(|flag| beta_capability_key(flag))
            .collect();
        for admission in probe_guard.take_unreported_beta_admissions(&repaired_keys) {
            self.record_accepted_beta(&admission, req, meta);
        }
        meta.cleared_capabilities
            .extend(probe_guard.settle_success_except(|key| untranslated.names(key)));
    }

    /// Record a held beta re-probe the upstream accepted as a verified
    /// positive, through the generation barrier at the generation that granted
    /// the admission, and ride a `verified` observation out on `meta` only when
    /// the verdict transitioned. A same-verdict refresh restates nothing a warm
    /// rebuild needs; a stale generation or a purge lease records nothing.
    ///
    /// Recording the positive also releases the admission: the resident
    /// negative is replaced, so its `in_flight` slot goes with it.
    fn record_accepted_beta(
        &self,
        admission: &ProbeAdmission,
        req: &ChatRequest,
        meta: &mut DispatchMeta,
    ) {
        // A beta key never enters the field namespace (a flag holds neither
        // `.` nor `:`), so the namespace refusal does not reach this call.
        let outcome = self.learned_capabilities.observe_accepted_beta_admitted(
            admission.admission,
            &admission.learned_key,
            &admission.feature,
            admission.provider_kind,
            Instant::now(),
        );
        let Ok(GenerationOutcome::Applied {
            value,
            generation: persistence_generation,
            incarnation,
        }) = outcome
        else {
            if outcome.is_err() {
                // Learning was disabled after the probe was granted: nothing is
                // recorded, but the claim is released so the slot is not stranded.
                let _ = self.learned_capabilities.record_probe_outcome_admitted(
                    admission.admission,
                    admission.claim,
                    &admission.learned_key,
                    &admission.feature,
                    admission.provider_kind,
                    crate::learned_capability::ProbeOutcome::OtherError,
                    Instant::now(),
                );
            }
            tracing::debug!(
                event = "probe_settlement_stale",
                state_key = %routectl_core::sanitize_for_log(&admission.state_key),
                capability_key = %admission.feature,
                attempted_outcome = "beta_accepted",
                "accepted beta re-probe not recorded: its admission predates the live capability generation",
            );
            return;
        };
        if value != PositiveOutcome::Recorded {
            return;
        }
        self.metrics.incr_verified_working();
        tracing::warn!(
            event = "observe",
            state_key = %routectl_core::sanitize_for_log(&admission.state_key),
            lane = %routectl_core::sanitize_for_log(&admission.learned_key),
            capability_key = %admission.feature,
            provider_kind = admission.provider_kind,
            evidence_class = BETA_ACCEPTED,
            direction = "verified",
            "beta re-probe accepted by the upstream; recorded as verified",
        );
        meta.capability_observations.push(CapabilityObserveEvent {
            persistence_generation,
            incarnation,
            state_key: admission.learned_key.clone(),
            capability_key: admission.feature.clone(),
            provider_kind: admission.provider_kind.to_string(),
            evidence_class: BETA_ACCEPTED.to_string(),
            direction: ObservationDirection::Verified,
            signal_tier: SignalTier::SelfIdentifying,
            source: EvidenceSource::Live,
            request_features: super::field_repair::request_feature_keys(
                self.field_repair_table(),
                req,
            ),
        });
    }

    /// Mint a `beta:<flag>` negative for each repaired flag, unless the flag
    /// was not a client beta on this request, is not a well-formed flag, the
    /// target forwards the client's credential, the learning switch is off,
    /// or an operator `force_supported` override masks it. A held re-probe
    /// for the same key settles instead of minting.
    fn learn_repaired_betas(
        &self,
        flags: &[String],
        target: &DispatchTarget,
        req: &ChatRequest,
        dedupe: &mut HashSet<LearnDedupeKey>,
        meta: &mut DispatchMeta,
        probe_guard: &mut LearnedProbeGuard,
    ) {
        if flags.is_empty() || !self.config.capability.enabled || target.use_forwarded_credential {
            return;
        }
        let Some(provider_kind) = target.provider_kind else {
            return;
        };
        for flag in flags {
            if !req.anthropic_beta.iter().any(|sent| sent.trim() == flag) {
                continue;
            }
            let Some(feature_key) = beta_capability_key(flag) else {
                tracing::debug!(
                    state_key = %routectl_core::sanitize_for_log(&target.state_key),
                    flag = %routectl_core::sanitize_for_log(flag),
                    "repaired beta flag is not a well-formed flag; not learned",
                );
                continue;
            };
            let Some(learned_key) = target.learned_key(&feature_key) else {
                // Skip this flag only: one flag's lookup never ends the loop early.
                continue;
            };
            if self.override_forces_supported(target, &feature_key, provider_kind) {
                continue;
            }
            let mut request_features =
                super::field_repair::request_feature_keys(self.field_repair_table(), req);
            request_features.push(feature_key.clone());
            let rejection = ProbeRejection {
                learned_key,
                feature_key: &feature_key,
                provider_kind,
                upstream_status: BETA_REJECTION_STATUS,
                request_features: &request_features,
            };
            if self.settle_probe_rejection(&rejection, dedupe, meta, probe_guard) {
                continue;
            }
            self.mint_learned_negative(
                LearnedMint {
                    learned_key: learned_key.to_string(),
                    feature_key,
                    state_key: &target.state_key,
                    provider_kind,
                    tier: SignalTier::SelfIdentifying,
                    phase: FailurePhase::F1,
                    upstream_status: BETA_REJECTION_STATUS,
                    upstream_code: None,
                    upstream_param: None,
                    request_features,
                },
                dedupe,
                meta,
            );
        }
    }
}

impl Router {
    /// Mint a `tool_changes` negative for the lane after the tool-change
    /// repair's stripped retry succeeded: the upstream refused the blocks and
    /// served the request without them. The same gates as a repaired beta
    /// flag: the learning switch, a forwarded credential, an operator
    /// `force_supported` mask, and a held re-probe that settles instead.
    /// `req` is the client's request, which carried the blocks.
    pub(super) fn learn_repaired_tool_changes(
        &self,
        target: &DispatchTarget,
        req: &ChatRequest,
        dedupe: &mut HashSet<LearnDedupeKey>,
        meta: &mut DispatchMeta,
        probe_guard: &mut LearnedProbeGuard,
    ) {
        if !self.config.capability.enabled || target.use_forwarded_credential {
            return;
        }
        let Some(provider_kind) = target.provider_kind else {
            return;
        };
        let feature_key = crate::feature_keys::TOOL_CHANGES;
        let request_features =
            super::field_repair::request_feature_keys(self.field_repair_table(), req);
        if !request_features.iter().any(|key| key == feature_key) {
            return;
        }
        let Some(learned_key) = target.learned_key(feature_key) else {
            return;
        };
        if self.override_forces_supported(target, feature_key, provider_kind)
            || self.settle_probe_rejection(
                &ProbeRejection {
                    learned_key,
                    feature_key,
                    provider_kind,
                    upstream_status: BETA_REJECTION_STATUS,
                    request_features: &request_features,
                },
                dedupe,
                meta,
                probe_guard,
            )
        {
            return;
        }
        self.mint_learned_negative(
            LearnedMint {
                learned_key: learned_key.to_string(),
                feature_key: feature_key.to_string(),
                state_key: &target.state_key,
                provider_kind,
                tier: SignalTier::SelfIdentifying,
                phase: FailurePhase::F1,
                upstream_status: BETA_REJECTION_STATUS,
                upstream_code: None,
                upstream_param: None,
                request_features,
            },
            dedupe,
            meta,
        );
    }
}

#[cfg(all(test, feature = "bedrock"))]
#[path = "beta_report_learn_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "beta_assembly_install_tests.rs"]
mod beta_assembly_install_tests;
