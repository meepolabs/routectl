//! The learning admission lifetime: the permission a piece of work holds to
//! change learned state, stamped where the work starts and checked under the
//! same guard as the mutation it permits.
//!
//! A router is published with the registry's current lifetime and keeps it.
//! Publishing a router with learning disabled closes that lifetime, so every
//! stamp taken before the publication is refused from then on. Turning
//! learning back on later opens nothing old: the replacement is published at
//! the new lifetime, and only work it admits may teach. A reload that gives a
//! provider entry another address closes the lifetime as well: work admitted
//! before it may describe the old address.
//!
//! Only TEACHING is gated: a new verdict, a refresh, a clear, a probe success
//! or a same-capability backoff. Releasing a claim, an operator purge, owner
//! sweeps, override expiry, boundary restatement and rebuild are not learning
//! and keep their ungated or generation-only doors.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::time::Instant;

use super::{
    AcceptedBetaEvidence, ClaimRelease, EntryVerdict, GenerationOutcome, Intent, LearnEvidence,
    LearnGate, LearnKey, LearnTarget, LearnedCapabilityRegistry, LearnedEntry, NegativeEvidence,
    ObserveOutcome, PositiveEvidence, PositiveOrder, PositiveOutcome, ProbeClaimId, ProbeOutcome,
    RegistryKey,
};
use crate::field_verdict::FieldVerdictKey;
use crate::state_key::StateKey;
use routectl_core::capability::{EvidenceSource, FailurePhase, MODEL_ACCESS, SignalTier};

/// Lifetimes start at one and only grow, so zero is never current.
const CLOSED_LIFETIME: u64 = 0;

/// The permission one piece of work holds to teach the shared registry.
///
/// Minted only by a router whose learning is enabled, at the point the work is
/// admitted, and carried to wherever the work settles. Never re-derived at
/// settlement: a stamp read from the registry or the live router at that point
/// would belong to whatever was published since, not to the work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LearningAdmission {
    /// The registry generation the admitting router was stamped with, presented
    /// to the generation barrier exactly as a bare generation was.
    generation: u64,
    /// The learning lifetime the admitting router was published at.
    lifetime: u64,
    /// The highest incarnation allocated when the stamp was minted. A resident
    /// entry stamped at or below it was already there when the work started;
    /// one stamped above it changed while the work was in flight.
    origin: u64,
}

impl LearningAdmission {
    /// A stamp at `generation` and `lifetime` with origin zero: it orders
    /// itself before every stamped mutation, so it never supersedes one.
    pub(crate) const fn new(generation: u64, lifetime: u64) -> Self {
        Self::at_origin(generation, lifetime, 0)
    }

    /// A stamp at `generation` and `lifetime`, taken when the incarnation
    /// high-water mark was `origin`.
    pub(crate) const fn at_origin(generation: u64, lifetime: u64, origin: u64) -> Self {
        Self {
            generation,
            lifetime,
            origin,
        }
    }

    /// A stamp whose lifetime is never current: every teaching operation it
    /// presents is refused, and a probe settlement under it only releases.
    pub(crate) const fn closed(generation: u64) -> Self {
        Self::new(generation, CLOSED_LIFETIME)
    }

    /// The generation the stamp presents to the generation barrier.
    pub(crate) const fn generation(self) -> u64 {
        self.generation
    }

    /// The learning lifetime the stamp was taken in.
    pub(crate) const fn lifetime(self) -> u64 {
        self.lifetime
    }

    /// The incarnation high-water mark the stamp was taken at.
    pub(crate) const fn origin(self) -> u64 {
        self.origin
    }
}

/// A negative observation whose outcome also says whether the key holds a
/// learned negative afterwards.
#[derive(Debug, Clone, Copy)]
struct ReportingNegative<'a>(NegativeEvidence<'a>);

impl LearnEvidence for ReportingNegative<'_> {
    type Outcome = (ObserveOutcome, bool);

    fn apply(
        self,
        registry: &LearnedCapabilityRegistry,
        entries: &mut BTreeMap<RegistryKey, LearnedEntry>,
        leased: &HashSet<RegistryKey>,
        key: &RegistryKey,
        now: Instant,
    ) -> (ObserveOutcome, bool) {
        let outcome = self.0.apply(registry, entries, leased, key, now);
        let negative = entries
            .get(key)
            .is_some_and(|entry| entry.verdict == EntryVerdict::Negative);
        (outcome, negative)
    }
}

/// The resident negative a refused re-probe backed off, read under the guard
/// that updated it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RefusedNegative {
    /// The attribution tier the negative was learned at.
    pub tier: SignalTier,
    /// The detection phase that attributed it.
    pub phase: FailurePhase,
    /// Where its evidence came from.
    pub source: EvidenceSource,
    /// Its observation count after the refusal.
    pub observations: u32,
    /// The instant the refusal was settled at.
    pub settled_at: Instant,
}

/// What a refused re-probe did to the entry it asked about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeRefusal {
    /// The request held the re-probe and its negative was backed off.
    BackedOff(RefusedNegative),
    /// The entry is there, but the request no longer holds its re-probe:
    /// nothing changed.
    HoldLost,
    /// No negative with routing authority is resident to back off.
    NoNegative,
}

/// Refused: the stamp's learning lifetime was closed, by a successful
/// publication that disabled learning or by a provider address change. Nothing
/// was touched, no incarnation was reserved and no seed-clear marker moved, so the caller emits no event,
/// bumps no metric and changes no sidecar state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LearningClosed;

/// What [`LearnedCapabilityRegistry::begin_addresses`] did.
pub struct AddressChange {
    /// The highest incarnation of anything learned at the earlier addresses.
    pub superseded_through: u64,
    /// `(state_key, feature_key, provider_kind)` of every dropped entry.
    pub dropped: Vec<(String, String, String)>,
}

impl LearnedCapabilityRegistry {
    /// The current learning lifetime, read in the documented lock order.
    pub(crate) fn learning_lifetime(&self) -> u64 {
        let _generation = self.generation.read();
        *self.learning_lifetime.read()
    }

    /// The highest incarnation allocated so far. Read where work is admitted,
    /// it orders that work after every mutation already stamped and before
    /// every one stamped later, without reference to wall time.
    pub(crate) fn incarnation_high_water(&self) -> u64 {
        *self.next_incarnation.read()
    }

    /// A stamp at the current generation, learning lifetime and incarnation
    /// high-water mark, for tests that drive a facade directly without a
    /// Router to mint one.
    #[cfg(test)]
    pub(crate) fn current_admission_for_tests(&self) -> LearningAdmission {
        LearningAdmission::at_origin(
            self.generation(),
            self.learning_lifetime(),
            self.incarnation_high_water(),
        )
    }

    /// Close the current learning lifetime and return the new one.
    ///
    /// Takes `generation` for WRITING first, which waits for every guarded
    /// operation in progress and excludes new ones until the bump is done:
    /// work stamped with the old lifetime either landed before this returns
    /// or is refused after it.
    ///
    /// Takes only registry locks and awaits nothing, so it is safe inside the
    /// publication transition's non-blocking callback contract.
    pub(crate) fn close_learning_lifetime(&self) -> u64 {
        let _generation = self.generation.write();
        self.note_acquired("generation");
        let mut lifetime = self.learning_lifetime.write();
        self.note_acquired("learning_lifetime");
        *lifetime = lifetime.saturating_add(1);
        *lifetime
    }

    /// Begin a new address for each provider entry in `moved`: close the
    /// learning lifetime, drop every fact and seed-clear marker of those
    /// entries, and return the mark that separates the two addresses.
    ///
    /// One step under the `generation` and `entries` write guards, so every
    /// mutation either landed before it, at or below the mark, or is refused or
    /// stamped above it. The mark is kept per entry for a purge that settles
    /// later. An entry a purge has leased is dropped too: its lease restores
    /// nothing. A `model_access` restriction is left to the reload step that
    /// forgets it and logs that.
    pub(crate) fn begin_addresses(&self, moved: &BTreeSet<&str>) -> AddressChange {
        let is_moved = |state_key: &str| {
            StateKey::parse(state_key).is_some_and(|lane| moved.contains(lane.provider_entry()))
        };
        let _generation = self.generation.write();
        self.note_acquired("generation");
        {
            let mut lifetime = self.learning_lifetime.write();
            self.note_acquired("learning_lifetime");
            *lifetime = lifetime.saturating_add(1);
        }
        let mut entries = self.entries.write();
        self.note_acquired("entries");
        let superseded_through = self.incarnation_high_water();
        let dropped: Vec<_> = entries
            .extract_if(.., |key, _| {
                key.feature_key != MODEL_ACCESS && is_moved(&key.state_key)
            })
            .map(|(key, _)| (key.state_key, key.feature_key, key.provider_kind))
            .collect();
        self.seed_clears
            .write()
            .retain(|key| !is_moved(&key.state_key));
        self.address_marks.write().extend(
            moved
                .iter()
                .map(|name| ((*name).to_string(), superseded_through)),
        );
        AddressChange {
            superseded_through,
            dropped,
        }
    }

    /// Whether `incarnation` of a fact on `state_key` belongs to an earlier
    /// address of its provider entry. Called with `entries` held, so the answer
    /// cannot change before the caller has acted on it.
    pub(super) fn precedes_address(&self, state_key: &str, incarnation: u64) -> bool {
        StateKey::parse(state_key)
            .and_then(|lane| {
                self.address_marks
                    .read()
                    .get(lane.provider_entry())
                    .copied()
            })
            .is_some_and(|mark| incarnation <= mark)
    }

    /// [`Self::observe_in_generation`] under a learning admission.
    pub(crate) fn observe_admitted(
        &self,
        admission: LearningAdmission,
        key: LearnKey<'_>,
        evidence: NegativeEvidence<'_>,
        now: Instant,
    ) -> Result<GenerationOutcome<ObserveOutcome>, LearningClosed> {
        let gate = LearnGate::Admitted(admission);
        Ok(self
            .learn_checked(gate, LearnTarget::Screened(key), evidence, now)?
            .map_value(|(outcome, _)| outcome))
    }

    /// [`Self::observe_admitted`] that also reports whether the key holds a
    /// learned negative once the observation is applied, read under the same
    /// guard. A pending outcome with no resident negative stored nothing: an
    /// inferred absence on a verified entry is dropped, not recorded.
    pub(crate) fn observe_reporting_admitted(
        &self,
        admission: LearningAdmission,
        key: LearnKey<'_>,
        evidence: NegativeEvidence<'_>,
        now: Instant,
    ) -> Result<GenerationOutcome<(ObserveOutcome, bool)>, LearningClosed> {
        let gate = LearnGate::Admitted(admission);
        let evidence = ReportingNegative(evidence);
        Ok(self
            .learn_checked(gate, LearnTarget::Screened(key), evidence, now)?
            .map_value(|(outcome, _)| outcome))
    }

    /// [`Self::observe_in_generation_with_observations`] under a learning
    /// admission.
    pub(crate) fn observe_counted_admitted(
        &self,
        admission: LearningAdmission,
        key: LearnKey<'_>,
        evidence: NegativeEvidence<'_>,
        now: Instant,
    ) -> Result<GenerationOutcome<(ObserveOutcome, u32)>, LearningClosed> {
        self.observe_counted_checked(
            LearnGate::Admitted(admission),
            LearnTarget::Screened(key),
            evidence,
            now,
        )
    }

    /// [`Self::observe_field_verdict_in_generation`] under a learning
    /// admission.
    pub(crate) fn observe_field_verdict_admitted(
        &self,
        admission: LearningAdmission,
        key: &FieldVerdictKey,
        evidence: NegativeEvidence<'_>,
        now: Instant,
    ) -> Result<GenerationOutcome<(ObserveOutcome, u32)>, LearningClosed> {
        let target = LearnTarget::Unscreened(LearnKey::field_verdict(key));
        self.observe_counted_checked(LearnGate::Admitted(admission), target, evidence, now)
    }

    /// [`Self::observe_positive_in_generation`] under a learning admission.
    pub(crate) fn observe_positive_admitted(
        &self,
        admission: LearningAdmission,
        key: LearnKey<'_>,
        source: EvidenceSource,
        evidence_class: Option<&str>,
        now: Instant,
    ) -> Result<GenerationOutcome<PositiveOutcome>, LearningClosed> {
        let evidence = PositiveEvidence {
            source,
            evidence_class,
            order: PositiveOrder::After(admission.origin()),
        };
        let gate = LearnGate::Admitted(admission);
        Ok(self
            .learn_checked(gate, LearnTarget::Screened(key), evidence, now)?
            .map_value(|(outcome, _)| outcome))
    }

    /// [`Self::observe_accepted_beta_in_generation`] under a learning
    /// admission.
    pub(crate) fn observe_accepted_beta_admitted(
        &self,
        admission: LearningAdmission,
        state_key: &str,
        feature_key_raw: &str,
        provider_kind: &str,
        now: Instant,
    ) -> Result<GenerationOutcome<PositiveOutcome>, LearningClosed> {
        let target = LearnTarget::Screened(LearnKey {
            state_key,
            feature_key_raw,
            provider_kind,
        });
        let evidence = AcceptedBetaEvidence {
            source: EvidenceSource::Live,
        };
        let gate = LearnGate::Admitted(admission);
        Ok(self
            .learn_checked(gate, target, evidence, now)?
            .map_value(|(outcome, _)| outcome))
    }

    /// [`Self::remove_keyed_in_generation`] under a learning admission: a
    /// clear is a change to learned state like any other.
    pub(crate) fn remove_keyed_admitted(
        &self,
        admission: LearningAdmission,
        state_key: &str,
        feature_key_raw: &str,
        provider_kind: &str,
    ) -> Result<GenerationOutcome<bool>, LearningClosed> {
        let key = Self::make_key(state_key, feature_key_raw, provider_kind);
        self.guarded_keyed_checked(
            admission.generation,
            Some(admission.lifetime),
            Some(&key),
            Intent::Mutate,
            feature_key_raw,
            |entries, _leased| Self::remove_keyed_in(entries, &key),
        )
    }

    /// [`Self::remove_field_verdict_in_generation`] under a learning
    /// admission.
    pub(crate) fn remove_field_verdict_admitted(
        &self,
        admission: LearningAdmission,
        key: &FieldVerdictKey,
    ) -> Result<GenerationOutcome<bool>, LearningClosed> {
        self.remove_keyed_admitted(
            admission,
            key.registry_key(),
            key.capability_key(),
            key.provider_kind(),
        )
    }

    /// [`Self::record_probe_outcome_in_generation`] under a learning admission,
    /// for the probe holding `claim`.
    ///
    /// [`ProbeOutcome::OtherError`] is a release, not learning, and applies
    /// whatever the lifetime. A `Success` or `SameCapabilityRejection` whose
    /// lifetime is closed changes no verdict and is refused, but its claim is
    /// still released, so a refused settlement never strands the re-probe
    /// slot. That release reserves no incarnation and moves no seed-clear
    /// marker. Every release frees the slot only while `claim` still holds
    /// it: a claim granted since an expiry or replacement is left alone. A
    /// `SameCapabilityRejection` whose claim no longer holds the slot changes
    /// nothing at all.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record_probe_outcome_admitted(
        &self,
        admission: LearningAdmission,
        claim: ProbeClaimId,
        state_key: &str,
        feature_key_raw: &str,
        provider_kind: &str,
        outcome: ProbeOutcome,
        now: Instant,
    ) -> Result<GenerationOutcome<()>, LearningClosed> {
        self.settle_probe_admitted(
            admission,
            claim,
            Self::make_key(state_key, feature_key_raw, provider_kind),
            outcome,
            now,
            |_, _| (),
        )
    }

    /// [`Self::record_probe_outcome_admitted`] for a
    /// [`ProbeOutcome::SameCapabilityRejection`], also reporting what it did,
    /// decided under the guard that did it.
    pub(crate) fn refuse_probe_admitted(
        &self,
        admission: LearningAdmission,
        claim: ProbeClaimId,
        state_key: &str,
        feature_key_raw: &str,
        provider_kind: &str,
        now: Instant,
    ) -> Result<GenerationOutcome<ProbeRefusal>, LearningClosed> {
        self.settle_probe_admitted(
            admission,
            claim,
            Self::make_key(state_key, feature_key_raw, provider_kind),
            ProbeOutcome::SameCapabilityRejection,
            now,
            |is_settled, entry| match entry {
                Some(_) if !is_settled => ProbeRefusal::HoldLost,
                Some(entry) if entry.restricts_routing() => {
                    ProbeRefusal::BackedOff(RefusedNegative {
                        tier: entry.signal,
                        phase: entry.phase,
                        source: entry.source,
                        observations: entry.observations,
                        settled_at: entry.last_seen,
                    })
                }
                _ => ProbeRefusal::NoNegative,
            },
        )
    }

    /// The settlement behind both doors above; `report` reads the entry it
    /// left resident, and whether the outcome took effect on it, under the
    /// same guard.
    fn settle_probe_admitted<T>(
        &self,
        admission: LearningAdmission,
        claim: ProbeClaimId,
        key: RegistryKey,
        outcome: ProbeOutcome,
        now: Instant,
        report: impl FnOnce(bool, Option<&LearnedEntry>) -> T,
    ) -> Result<GenerationOutcome<T>, LearningClosed> {
        let release = ClaimRelease::Held(claim);
        let lifetime = (outcome != ProbeOutcome::OtherError).then_some(admission.lifetime);
        let intent = match outcome {
            ProbeOutcome::SameCapabilityRejection => Intent::MutateHeld(claim),
            ProbeOutcome::Success | ProbeOutcome::OtherError => Intent::Mutate,
        };
        let settled = self.guarded_keyed_checked(
            admission.generation,
            lifetime,
            Some(&key),
            intent,
            &key.feature_key,
            |entries, _leased| {
                let is_settled = self.record_probe_outcome_in(entries, &key, outcome, release, now);
                report(is_settled, entries.get(&key))
            },
        );
        if settled.is_err() {
            let _ = self.guarded_keyed(
                admission.generation,
                Some(&key),
                Intent::Read,
                &key.feature_key,
                |entries, _leased| {
                    if let Some(entry) = entries.get_mut(&key) {
                        entry.release_claim(release);
                    }
                },
            );
        }
        settled
    }

    /// Run `f` only while `admission`'s learning lifetime is current, with the
    /// check and `f` under one hold of the `generation` read lock: a close
    /// that starts meanwhile waits for `f`, and a close that landed first
    /// means `f` never runs and is dropped.
    ///
    /// For state kept beside the registry that a teaching settlement changes
    /// (a canary's suspension and its charge to the wrong-repair alarm), so it
    /// moves only under the same permission the registry write it precedes
    /// needs. `f` takes no registry lock and does not block.
    pub(crate) fn with_open_admission<T>(
        &self,
        admission: LearningAdmission,
        f: impl FnOnce() -> T,
    ) -> Result<T, LearningClosed> {
        let _generation = self.generation.read();
        self.note_acquired("generation");
        let current = *self.learning_lifetime.read();
        self.note_acquired("learning_lifetime");
        if admission.lifetime != current {
            return Err(LearningClosed);
        }
        Ok(f())
    }

    /// [`Self::close_learning_lifetime`], or `None` without waiting when any
    /// guarded operation holds `generation`.
    #[cfg(test)]
    pub(crate) fn try_close_learning_lifetime(&self) -> Option<u64> {
        let _generation = self.generation.try_write()?;
        let mut lifetime = self.learning_lifetime.write();
        *lifetime = lifetime.saturating_add(1);
        Some(*lifetime)
    }
}
