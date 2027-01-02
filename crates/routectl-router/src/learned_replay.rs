//! Reasoning-replay learned lifecycle: keying, two-phase learn,
//! single-flight admission, and the decay settlement paths.
//!
//! The learned-capability registry ([`LearnedCapabilityRegistry`]) owns
//! storage and decay, so warm rebuild, doctor surfacing, the
//! override-change expiry sweep and the events ledger all apply to a replay
//! negative unchanged. A committed replay negative is refreshed on a flat
//! `decay` window (it re-acts through `observe`, not the registry's
//! geometric re-probe backoff, which only `record_probe_outcome` drives).
//! This module owns the DYNAMICS specific to reasoning
//! replay, which the generic registry cannot express on its own:
//!
//! - **Keying.** A learned replay truth is per-`(scheme_tag, target_lane)`,
//!   never per-nickname. The lane is the target's [`StateKey`] -- the
//!   egressing provider entry plus its configured upstream -- the same
//!   identity every other learned acceptance fact keys on, so two nicknames
//!   for one endpoint share ONE learned entry and a different upstream on
//!   the same provider entry starts fresh. The caller-controlled model
//!   string never enters a key.
//! - **Two-phase learn.** The upstream rejection alone does NOT persist a
//!   negative. It opens PROVISIONAL, request-local state; the negative is
//!   persisted only once the stripped repair actually succeeds
//!   ([`ReplayProbeGuard::commit`]). A repair that fails, or an unrelated
//!   error, drops the provisional state without learning
//!   (`ReplayProbeGuard::release`). Persisting on the rejection alone
//!   would let one misread request fault silently disable working
//!   reasoning continuity until decay.
//! - **Single-flight.** Only ONE in-flight request carries artifacts for an
//!   unknown or lapsed pair; concurrent callers strip while that probe is
//!   unresolved. Otherwise N parallel requests each carry, each get
//!   rejected, and each repair -- N times the cost for one fact.
//! - **Decay round-trip.** A lapsed entry admits exactly one carry; that
//!   carry succeeding CLEARS the entry (an upstream fix re-enables
//!   continuity), the same rejection REFRESHES it, an unrelated error
//!   RELEASES it unchanged.
//!
//! # Emission
//!
//! A committed negative returns a [`CapabilityLearnEvent`], which the
//! dispatch layer pushes onto `meta.learned_capabilities` for the
//! best-effort usage-capture drain. No ledger schema change is involved:
//! the row's verdict / phase / source / tier are open-set tolerant tokens
//! and it carries only normalized keys -- never a request body, a reasoning
//! artifact, or an artifact id. Nothing in this module's API can accept
//! one.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Instant;

use parking_lot::Mutex;
use routectl_core::ReplayScheme;
use routectl_core::capability::{
    EvidenceSource, FailurePhase, REASONING_REPLAY, SignalTier, normalize_capability_key,
};

use crate::learned_capability::{LearnedCapabilityRegistry, NegativeState, RecordedLearnedEntry};
use crate::router::{CapabilityClearedEvent, CapabilityLearnEvent};
use crate::state_key::StateKey;

/// The outcome of asking to carry reasoning artifacts for a pair.
///
/// Four distinct answers, because the caller acts differently on each and
/// collapsing any two loses information it needs. In particular `Stale` is NOT
/// `Acting`: a superseded Router must not decide to strip on state that belongs
/// to the replacement generation.
pub enum ReplayAdmission<'a> {
    /// This request is the probe: carry the artifacts and settle the guard.
    Admitted(ReplayProbeGuard<'a>),
    /// An acting negative is resident: strip.
    Acting,
    /// Another request already carries this pair and its probe is unresolved:
    /// strip while that probe runs.
    Carried,
    /// This Router's generation may not read the pair. The caller falls back to
    /// its no-verdict path rather than stripping on the live generation's state.
    Stale,
}

// Both accessors are test-only, and `admitted` returns a guard borrowing `'a`,
// so the lifetime is named rather than elided.
/// Test-only conveniences.
///
/// Production never uses these: it matches all four variants explicitly, because
/// each demands a different action, and collapsing any two is exactly the defect
/// the four-way split exists to prevent. The whole block is `#[cfg(test)]` so
/// that stays true by construction rather than by convention.
#[cfg(test)]
#[allow(clippy::elidable_lifetime_names)]
impl<'a> ReplayAdmission<'a> {
    /// The guard when admitted, or `None` for any other outcome.
    pub(crate) fn admitted(self) -> Option<ReplayProbeGuard<'a>> {
        match self {
            Self::Admitted(guard) => Some(guard),
            _ => None,
        }
    }

    /// Whether this Router's generation may not read the pair.
    pub(crate) const fn is_stale(&self) -> bool {
        matches!(self, Self::Stale)
    }
}

/// Separator between the replay capability key and the artifact scheme
/// token inside a learned replay capability key.
const SCHEME_SEPARATOR: char = ':';

/// Stable token for a validator family. It lands inside registry keys and
/// the emitted ledger row, so it is a versioned, internal ledger contract:
/// a changed token re-partitions historical rows.
const fn scheme_token(scheme: ReplayScheme) -> &'static str {
    match scheme {
        ReplayScheme::Codex => "codex",
        ReplayScheme::Mantle => "mantle",
        ReplayScheme::Gray => "gray",
    }
}

/// The identity of one learned replay truth: an artifact scheme replayed
/// onto a target lane.
///
/// Identity is `(scheme_tag, target_lane)`, split across the underlying
/// registry's two key halves:
///
/// - the lane half is the target's [`StateKey`] (`provider_entry#upstream`),
///   shared with every other learned fact on that endpoint.
/// - the capability half is `reasoning_replay:<artifact scheme token>`, the
///   namespace identity, so artifacts of different provenance replayed onto
///   one lane settle independently.
///
/// `provider_kind` rides along because every registry call normalizes the
/// capability key with it; it is a property of the same provider entry the
/// lane names, so it never splits the identity.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ReplayLearnKey {
    lane: StateKey,
    capability_key: String,
    provider_kind: String,
}

impl ReplayLearnKey {
    /// Build the key for replaying `artifact`-scheme reasoning onto `lane`.
    #[must_use]
    pub fn new(lane: &StateKey, provider_kind: &str, artifact: ReplayScheme) -> Self {
        let capability_key = format!(
            "{REASONING_REPLAY}{SCHEME_SEPARATOR}{}",
            scheme_token(artifact)
        );
        Self {
            // Normalize once at construction so every registry call and the
            // emitted row meet on one canonical string.
            capability_key: normalize_capability_key(&capability_key, provider_kind),
            lane: lane.clone(),
            provider_kind: provider_kind.to_string(),
        }
    }

    /// Whether this is the pair the learned entry `recorded` is about.
    pub(crate) fn names(&self, recorded: &RecordedLearnedEntry) -> bool {
        self.capability_key == recorded.entry.feature_key
            && self.lane_key() == recorded.entry.state_key
            && self.provider_kind == recorded.provider_kind
    }

    /// The serialized lane this entry is keyed on.
    fn lane_key(&self) -> &str {
        self.lane.as_lane_key()
    }

    /// The normalized capability key this entry is keyed on. Only the tests
    /// that pin key normalization read it back out; the lifecycle itself
    /// passes the whole key around.
    #[cfg(test)]
    pub fn capability_key(&self) -> &str {
        &self.capability_key
    }
}

/// Two-phase, single-flight lifecycle over the learned-capability registry
/// for reasoning-replay pairs.
#[derive(Debug)]
pub struct ReplayLearnRegistry {
    learned: Arc<LearnedCapabilityRegistry>,
    /// Pairs whose carry is unresolved. Purely request-local coordination:
    /// nothing here is persisted, and every settlement path -- including a
    /// dropped guard -- clears its entry.
    /// Shared across facade rebuilds.
    ///
    /// An `Arc` rather than an owned `Mutex`: a carry outstanding when a reload
    /// lands settles through the OLD facade, and it must release the same set the
    /// replacement facade admits from. Two separate sets would let a second
    /// concurrent carry in for a pair already in flight -- the N-parallel-repairs
    /// cost single-flight exists to prevent -- or leave a key latched forever.
    in_flight: Arc<Mutex<HashSet<ReplayLearnKey>>>,
}

impl ReplayLearnRegistry {
    /// The shared learned-capability registry this facade writes through.
    ///
    /// Exposed so a reload can verify the facade was rebuilt against the
    /// registry the replacement Router shares. A facade left pointing at a
    /// discarded registry would swallow every later replay settlement.
    /// The shared learned-capability registry, for tests that assert against the
    /// store the facade writes through.
    #[cfg(test)]
    pub(crate) const fn learned(&self) -> &Arc<LearnedCapabilityRegistry> {
        &self.learned
    }

    /// Whether this facade and `other` share one in-flight set.
    ///
    /// Exposed so a reload can verify the rebuild shared the set rather than
    /// copying it -- a copy passes every value check while breaking
    /// single-flight across the swap.
    #[cfg(test)]
    pub(crate) fn shares_in_flight_with(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.in_flight, &other.in_flight)
    }

    #[cfg(test)]
    pub(crate) const fn registry_arc(&self) -> &Arc<LearnedCapabilityRegistry> {
        &self.learned
    }

    /// Rebuild this facade against `learned`, carrying the in-flight
    /// single-flight admissions across.
    ///
    /// The in-flight set is request-local coordination, not persisted state,
    /// but it must survive a reload: a carry outstanding when the swap lands
    /// still has a guard that will settle against the NEW facade, and an empty
    /// set there would admit a second concurrent carry for the same pair --
    /// exactly the N-parallel-repairs cost single-flight exists to prevent.
    #[must_use]
    pub fn rebuilt_on(&self, learned: Arc<LearnedCapabilityRegistry>) -> Self {
        Self {
            learned,
            // The SAME set, not a copy: an old guard's release must be visible to
            // the replacement facade's admission check.
            in_flight: Arc::clone(&self.in_flight),
        }
    }

    /// Wrap the shared learned-capability registry.
    #[must_use]
    pub fn new(learned: Arc<LearnedCapabilityRegistry>) -> Self {
        Self {
            learned,
            in_flight: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    /// Claim the single-flight carry slot for `key`.
    ///
    /// `Some(guard)` means THIS request is the probe: carry the reasoning
    /// artifacts and settle the guard with the outcome. `None` means strip
    /// the artifacts -- either an acting negative is resident, or another
    /// request already carries this pair and its probe is unresolved.
    ///
    /// A lapsed negative is admissible: exactly one caller gets the guard
    /// and re-verifies the pair against live upstream behavior.
    #[cfg(test)]
    pub fn admit_provisional(
        &self,
        key: &ReplayLearnKey,
        generation: u64,
        now: Instant,
    ) -> ReplayAdmission<'_> {
        let admission = crate::learned_capability::LearningAdmission::new(
            generation,
            self.learned.learning_lifetime(),
        );
        self.admit_provisional_as(key, admission, now)
    }

    /// Claim the single-flight carry slot for `key` under `admission`, the
    /// permission the admitting Router minted. Its settlement teaches only
    /// while that admission's learning lifetime is current.
    pub(crate) fn admit_provisional_as(
        &self,
        key: &ReplayLearnKey,
        admission: crate::learned_capability::LearningAdmission,
        now: Instant,
    ) -> ReplayAdmission<'_> {
        let generation = admission.generation();
        // The claim is taken under the in-flight lock together with the
        // decay read, so two callers racing an unknown pair cannot both
        // observe "absent" and both carry.
        let mut in_flight = self.in_flight.lock();
        if in_flight.contains(key) {
            return ReplayAdmission::Carried;
        }
        // Validated atomically WITH the decay read: a stale generation must not
        // reach a strip decision derived from the replacement's state.
        let Some((state, admitted_generation)) =
            self.negative_state_in_generation(key, generation, now)
        else {
            return ReplayAdmission::Stale;
        };
        match state {
            NegativeState::Acting => ReplayAdmission::Acting,
            NegativeState::Absent | NegativeState::Lapsed => {
                in_flight.insert(key.clone());
                ReplayAdmission::Admitted(ReplayProbeGuard {
                    registry: self,
                    key: key.clone(),
                    settled: false,
                    admission: crate::learned_capability::LearningAdmission::new(
                        admitted_generation,
                        admission.lifetime(),
                    ),
                })
            }
        }
    }

    /// Whether an acting learned negative currently forces a strip for this
    /// pair, independent of any in-flight probe. Read-only: it never claims
    /// the carry slot. Test-only: the dispatch path settles through
    /// `admit_provisional`, which reads the same state while claiming.
    /// Reads through the GENERATION-AWARE path even though it is test-only, so
    /// the ungated registry method has no caller anywhere in this crate. A
    /// stale read reports `false`: there is no verdict this generation may act
    /// on.
    #[cfg(test)]
    pub fn is_negative_acting(&self, key: &ReplayLearnKey, now: Instant) -> bool {
        matches!(
            self.negative_state_in_generation(key, self.learned.generation(), now),
            Some((NegativeState::Acting, _))
        )
    }

    /// The decay state for `generation`, validated atomically with the read.
    ///
    /// `None` means the guarded read was refused (a purge holds the key's
    /// lease); the generation alone never refuses. The caller treats it as its
    /// own distinct outcome rather than deciding to strip.
    fn negative_state_in_generation(
        &self,
        key: &ReplayLearnKey,
        generation: u64,
        now: Instant,
    ) -> Option<(NegativeState, u64)> {
        self.learned.negative_state_in_generation(
            generation,
            key.lane_key(),
            &key.capability_key,
            &key.provider_kind,
            now,
        )
    }

    /// Every pair whose carry a request holds now.
    pub(crate) fn held_keys(&self) -> HashSet<ReplayLearnKey> {
        self.in_flight.lock().clone()
    }

    fn release_slot(&self, key: &ReplayLearnKey) {
        self.in_flight.lock().remove(key);
    }
}

/// The single-flight carry claim for one `(scheme_tag, target_lane)` pair.
///
/// Holding this guard is the PROVISIONAL phase: no negative is persisted
/// while it lives. Exactly one settlement applies:
///
/// - [`commit`](ReplayProbeGuard::commit) -- the carry was rejected AND the
///   stripped repair succeeded: persist (or refresh) the negative.
/// - [`clear`](ReplayProbeGuard::clear) -- the carry SUCCEEDED: the pair
///   works; drop any resident negative.
/// - `release` -- the repair failed, or the request hit an unrelated error:
///   learn nothing, leave any resident entry exactly as it was.
///
/// Dropping the guard without settling releases the slot as `release`
/// would, so an early return, a `?` propagation, or a client disconnect can
/// never strand a pair behind a permanently claimed slot -- and can never
/// learn by omission either.
#[derive(Debug)]
pub struct ReplayProbeGuard<'a> {
    registry: &'a ReplayLearnRegistry,
    key: ReplayLearnKey,
    /// Set by whichever settlement runs, so the subsequent `Drop` cannot
    /// free a slot a different request has since claimed.
    settled: bool,
    /// The capability-registry generation this carry was admitted under.
    ///
    /// Settlement lands after the repaired retry, and a reload can complete in
    /// between. The generation is a persistence stamp: a generation change
    /// alone refuses nothing, so the carry still persists across a reload. A
    /// refused settlement (a purge holds the key's lease, or the learning
    /// lifetime closed) persists nothing and emits no row. The in-flight slot
    /// is released either way: it is request-local coordination, shared across
    /// facade rebuilds, and leaking it would latch the pair forever.
    ///
    /// The admission also carries the learning lifetime the carry was admitted
    /// in: once that lifetime is closed, neither settlement teaches, even
    /// after learning is enabled again.
    admission: crate::learned_capability::LearningAdmission,
}

impl ReplayProbeGuard<'_> {
    /// Phase two: the stripped repair succeeded, so the rejection is
    /// confirmed as a real replay incompatibility. Persists the negative
    /// (refreshing a resident or lapsed one) and returns the emission row
    /// for `meta.learned_capabilities`.
    ///
    /// A refresh re-stamps the base decay window rather than applying the
    /// registry's geometric re-probe backoff: this is a corroborated
    /// self-identifying observation, not a failed probe, so a chronically
    /// broken pair re-verifies once per base decay by design (spec: the same
    /// rejection REFRESHES). The backoff ladder is reserved for the
    /// registry's own `record_probe_outcome` re-probe path.
    ///
    /// `request_features` is the request's derived in-flight feature set;
    /// no request body, artifact, or artifact id can enter the row.
    /// `None` when learning was closed after the carry was admitted, when
    /// an operator purge holds this pair's lease, or when the incarnation
    /// sequence is exhausted (a generation change alone refuses nothing) --
    /// nothing is persisted and no row rides out for any of them, because
    /// the negative would be attributed to a mutation that never happened.
    /// The in-flight slot is released on every arm, including these refusals.
    #[must_use]
    pub fn commit(
        mut self,
        upstream_status: u16,
        request_features: Vec<String>,
        now: Instant,
    ) -> Option<CapabilityLearnEvent> {
        self.settled = true;
        let key = self.key.clone();
        // A rejection corroborated by a successful stripped repair is direct
        // proof, not an inference: it acts on this one observation. The
        // observation count rides out of the SAME guarded critical section
        // the mutation ran under, via `observe_in_generation_with_observations`,
        // rather than a second, unguarded `snapshot()` call after the guard
        // releases -- a concurrent purge or sibling mutation between those two
        // calls could otherwise report a count this mutation never produced.
        let observed = self.registry.learned.observe_counted_admitted(
            self.admission,
            crate::learned_capability::LearnKey {
                state_key: key.lane_key(),
                feature_key_raw: &key.capability_key,
                provider_kind: &key.provider_kind,
            },
            crate::learned_capability::NegativeEvidence {
                tier: SignalTier::SelfIdentifying,
                phase: FailurePhase::F1,
                source: EvidenceSource::Live,
                // An ordinary refusal carries no evidence class (a refused
                // re-probe and the positive-detection verdicts do), matching
                // what the ledger persists for this shape.
                evidence_class: None,
            },
            now,
        );
        let Ok(observed) = observed else {
            self.registry.release_slot(&key);
            tracing::debug!(
                event = "replay_learn_closed",
                state_key = %key.lane.for_log(),
                capability_key = %key.capability_key,
                "reasoning-replay settlement refused: learning was closed after \
                 this carry was admitted"
            );
            return None;
        };
        // The generation comes FROM the mutation, under its guard.
        let (observations, persistence_generation, incarnation) = match observed {
            crate::learned_capability::GenerationOutcome::Applied {
                value: (outcome, observations),
                incarnation,
                generation,
            } => {
                // `Refused` is the per-lane beta bound, and a replay key is never a beta flag.
                debug_assert_ne!(outcome, crate::learned_capability::ObserveOutcome::Refused);
                (observations, generation, incarnation)
            }
            crate::learned_capability::GenerationOutcome::Stale => {
                self.registry.release_slot(&key);
                tracing::debug!(
                    event = "replay_learn_stale",
                    state_key = %key.lane.for_log(),
                    capability_key = %key.capability_key,
                    "reasoning-replay settlement refused: its carry predates the live \
                     capability generation"
                );
                return None;
            }
            crate::learned_capability::GenerationOutcome::Reserved => {
                self.registry.release_slot(&key);
                tracing::debug!(
                    event = "replay_learn_reserved",
                    state_key = %key.lane.for_log(),
                    capability_key = %key.capability_key,
                    "reasoning-replay settlement refused: an operator purge holds \
                     this pair's lease"
                );
                return None;
            }
            crate::learned_capability::GenerationOutcome::Exhausted => {
                self.registry.release_slot(&key);
                tracing::debug!(
                    event = "replay_learn_exhausted",
                    state_key = %key.lane.for_log(),
                    capability_key = %key.capability_key,
                    "reasoning-replay settlement refused: the incarnation sequence \
                     is exhausted"
                );
                return None;
            }
            // Unreachable for this identity: the namespace refusal applies only
            // to the generic entry points, never to this one's own key.
            crate::learned_capability::GenerationOutcome::FieldNamespace => {
                self.registry.release_slot(&key);
                return None;
            }
        };
        self.registry.release_slot(&key);
        tracing::info!(
            event = "replay_learn_commit",
            state_key = %key.lane.for_log(),
            capability_key = %key.capability_key,
            upstream_status,
            observations,
            "reasoning-replay negative persisted after a successful stripped repair",
        );
        Some(CapabilityLearnEvent {
            persistence_generation,
            incarnation,
            state_key: key.lane_key().to_string(),
            capability_key: key.capability_key,
            provider_kind: key.provider_kind,
            signal_tier: SignalTier::SelfIdentifying,
            observations,
            upstream_status,
            remapped: false,
            request_features,
            phase: FailurePhase::F1,
            source: EvidenceSource::Live,
            value: None,
            evidence_class: None,
            settled_at: None,
        })
    }

    /// The carried request SUCCEEDED: the pair replays cleanly. Drops any
    /// resident negative so continuity is re-enabled at once rather than
    /// after the remaining decay.
    ///
    /// Returns a [`CapabilityClearedEvent`] when a resident (lapsed) entry was
    /// actually removed, so the caller rides the clear out on the dispatch meta
    /// and a warm rebuild does not resurrect the negative from the ledger. A
    /// carry that never had a resident entry (an absent pair admitted for its
    /// first probe) clears nothing and returns `None`.
    ///
    /// A `Stale`, `Reserved`, or `Exhausted` removal is likewise inert and
    /// returns `None`, each logged with a diagnostic naming its own refusal
    /// rather than a generic one. The in-flight slot is released on every arm.
    pub fn clear(mut self) -> Option<CapabilityClearedEvent> {
        self.settled = true;
        let Ok(removed) = self.registry.learned.remove_keyed_admitted(
            self.admission,
            self.key.lane_key(),
            &self.key.capability_key,
            &self.key.provider_kind,
        ) else {
            self.registry.release_slot(&self.key);
            tracing::debug!(
                event = "replay_clear_closed",
                state_key = %self.key.lane.for_log(),
                capability_key = %self.key.capability_key,
                "reasoning-replay clear refused: learning was closed after this \
                 carry was admitted"
            );
            return None;
        };
        // A lease-refused, stale, or exhausted removal clears nothing and
        // emits nothing: all three are refusals, so none may produce an
        // event.
        let (cleared, persistence_generation, incarnation) = match removed {
            crate::learned_capability::GenerationOutcome::Applied {
                value,
                incarnation,
                generation,
            } => (value, generation, incarnation),
            crate::learned_capability::GenerationOutcome::Stale => {
                self.registry.release_slot(&self.key);
                tracing::debug!(
                    event = "replay_clear_stale",
                    state_key = %self.key.lane.for_log(),
                    capability_key = %self.key.capability_key,
                    "reasoning-replay clear refused: its carry predates the live \
                     capability generation"
                );
                return None;
            }
            crate::learned_capability::GenerationOutcome::Reserved => {
                self.registry.release_slot(&self.key);
                tracing::debug!(
                    event = "replay_clear_reserved",
                    state_key = %self.key.lane.for_log(),
                    capability_key = %self.key.capability_key,
                    "reasoning-replay clear refused: an operator purge holds this \
                     pair's lease"
                );
                return None;
            }
            crate::learned_capability::GenerationOutcome::Exhausted => {
                self.registry.release_slot(&self.key);
                tracing::debug!(
                    event = "replay_clear_exhausted",
                    state_key = %self.key.lane.for_log(),
                    capability_key = %self.key.capability_key,
                    "reasoning-replay clear refused: the incarnation sequence is \
                     exhausted"
                );
                return None;
            }
            // Unreachable for this identity: the namespace refusal applies only
            // to the generic entry points, never to this one's own key.
            crate::learned_capability::GenerationOutcome::FieldNamespace => {
                self.registry.release_slot(&self.key);
                return None;
            }
        };
        self.registry.release_slot(&self.key);
        if !cleared {
            return None;
        }
        tracing::info!(
            event = "replay_learn_clear",
            state_key = %self.key.lane.for_log(),
            capability_key = %self.key.capability_key,
            "lapsed reasoning-replay negative cleared by a successful carry",
        );
        Some(CapabilityClearedEvent {
            persistence_generation,
            incarnation,
            state_key: self.key.lane_key().to_string(),
            capability_key: self.key.capability_key.clone(),
            provider_kind: self.key.provider_kind.clone(),
        })
    }

    /// Settle WITHOUT learning: the stripped repair failed, or the request
    /// hit an error unrelated to replay. Any resident entry is left exactly
    /// as it was, so the next request re-verifies rather than inheriting a
    /// conclusion nothing proved. The dispatch path reaches this same
    /// no-learn settlement by dropping an unsettled guard (see [`Drop`]); an
    /// explicit call is exercised only by the tests.
    #[cfg(test)]
    pub fn release(mut self) {
        self.settled = true;
        self.registry.release_slot(&self.key);
    }
}

impl Drop for ReplayProbeGuard<'_> {
    fn drop(&mut self) {
        if !self.settled {
            self.registry.release_slot(&self.key);
        }
    }
}

#[cfg(test)]
#[path = "learned_replay_tests.rs"]
mod tests;
