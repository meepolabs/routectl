//! Learned-capability registry: in-memory, interior-locked store of the
//! per-(target, feature) negatives the router learns from upstream
//! request faults.
//!
//! A target that rejects a capability (either by naming it outright --
//! self-identifying -- or via a corroborated free-text inference) earns a
//! learned negative here; the dispatch path consults the registry to
//! route away from that target for that feature until the negative decays
//! into a single re-probe. The registry owns only the data structure and
//! its state machine: capture points, the ledger, and the dispatch wiring
//! live in the router.
//!
//! # Keys and normalization
//!
//! Entries are keyed by `(state_key, feature_key)`, where `state_key` is
//! the serialized learned lane (`provider_entry#upstream`, see
//! [`crate::state_key::StateKey`]) and `feature_key` is the capability key
//! AFTER [`normalize_capability_key`]. Every mutating and
//! querying entry point runs the raw feature key through normalization
//! with the caller's provider kind, so an inserted negative and a later
//! lookup meet on identical keys regardless of the raw provider token
//! shape.
//!
//! # Concurrency
//!
//! State lives behind a family of locks taken in one fixed order --
//! `generation -> pending_generation -> entries -> purge_leases ->
//! seed_clears` -- enforced by
//! [`LearnedCapabilityRegistry::guarded_keyed`], the single choke point every
//! generation-validated, per-key operation runs through. Calling
//! [`LearnedCapabilityRegistry::acting_negative_for`] directly (bypassing
//! generation validation) still takes a shared read lock for the
//! overwhelmingly common non-expired case and never contends, upgrading to
//! an exclusive write only to claim the single re-probe slot on the rare
//! lapse. The generation-guarded entry point
//! ([`LearnedCapabilityRegistry::beta_reading_in_generation`]) does NOT get
//! that fast path: `guarded_keyed` takes the `entries` write lock
//! unconditionally for every generation-validated call (read or mutate), since
//! a purge reservation (`prepare_purge`) needs the same two locks in the same
//! order and a read-then-maybe-write shape here would reopen the AB/BA hazard
//! this module exists to close.
//!
//! # Time
//!
//! Every method takes `now: Instant` so tests drive the decay / window /
//! backoff state machine deterministically, matching the per-model
//! runtime gate's now-parameter style.

use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::{RwLock, RwLockReadGuard};
// Only the test-only hook slots need a Mutex.
#[cfg(test)]
use parking_lot::Mutex;
use routectl_core::capability::{
    EvidenceSource, FailurePhase, SignalTier, Verdict, normalize_capability_key,
};

use crate::beta_capability::{BetaSeedScope, capability_key_is_beta};

#[path = "learned_capability_admission.rs"]
mod admission;
pub use admission::AddressChange;
#[path = "learned_capability_probe_clear.rs"]
mod probe_clear;
use crate::field_capability::learned_key_enters_field_namespace;
use crate::field_verdict::FieldVerdictKey;
use crate::field_verdict_value::VerdictValue;
pub use admission::{LearningAdmission, LearningClosed, ProbeRefusal, RefusedNegative};
pub use probe_clear::{FieldVerdictPresence, FieldVerdictStamp};

/// Default resident-entry ceiling. A safety valve, not a cache policy:
/// eviction should never fire at solo-local volume.
pub const DEFAULT_MAX_ENTRIES: usize = 1024;

/// Resident beta-flag entries one lane may hold under one provider kind.
///
/// The same per-lane bound the provider-side rejected-beta memory applied, so
/// a client spraying flags keeps the footprint it always had and cannot push
/// non-beta facts out through the global cap: a new beta key past this bound
/// evicts the lane's own beta entry with the fewest observations instead
/// (the latest `first_seen` among equals), so a burst of new flags churns
/// among itself rather than displacing established entries. The bound is
/// hard: when every resident beta entry on the lane is leased, the new key is
/// refused rather than admitted over it.
pub const MAX_BETA_ENTRIES_PER_LANE: usize = 32;

/// A re-probe's backoff window never exceeds this multiple of the base
/// decay, no matter how many consecutive probes have failed.
const MAX_BACKOFF_MULTIPLE: u32 = 30;

/// Backoff jitter is bounded to `+/- (decay / JITTER_DIVISOR)`.
const JITTER_DIVISOR: u32 = 8;

/// How long past its decay deadline a negative the free token-count re-check
/// owns keeps acting before it falls back to the generic re-probe.
///
/// The re-check is the only recovery such a negative normally has, and it can
/// end without an answer (its job exhausted or tombstoned for the
/// incarnation). The backstop bounds how long a negative can stay stuck that
/// way. A fixed span rather than a multiple of the decay window: a zero decay
/// window must not hand a re-check-owned negative to an ordinary success.
pub const RECHECK_BACKSTOP: Duration = Duration::from_hours(48);

/// The earliest [`Instant`] this platform can hold.
fn first_instant() -> Instant {
    let mut first = Instant::now();
    let mut step = Duration::MAX;
    while !step.is_zero() {
        match first.checked_sub(step) {
            Some(earlier) => first = earlier,
            None => step /= 2,
        }
    }
    first
}

/// Whether a negative stamped with `expires_at` has lapsed into a
/// re-verification at `now`: at its decay deadline for an ordinary negative,
/// [`RECHECK_BACKSTOP`] later for one the free re-check owns.
///
/// The one lapse rule: the dispatch path and the display surfaces both read
/// it, so the action the doctor reports is the one dispatch takes.
pub fn negative_lapsed(expires_at: Instant, recheck_owned: bool, now: Instant) -> bool {
    let deadline = if recheck_owned {
        expires_at.checked_add(RECHECK_BACKSTOP)
    } else {
        Some(expires_at)
    };
    deadline.is_some_and(|deadline| now >= deadline)
}

/// Internal map key. `state_key` is used verbatim; `feature_key` is
/// always the capability key normalized under `provider_kind`.
///
/// `provider_kind` is the kind of the write that created the entry, and it is
/// part of the identity: one registry spans Router generations, so a request
/// still holding an outgoing Router can read or write a lane after a reload
/// changed its provider entry's kind. Keyed by kind, each Router reads and
/// writes only its own kind's version, and nothing on the hot path has to
/// remove another kind's version to keep it from acting. Versions the
/// published config no longer owns are removed by the reload owner sweep and
/// skipped by boot replay; until then a stray version occupies capacity and
/// acts for no one.
///
/// Ordered with `state_key` first so every entry on one lane is a contiguous
/// range of the map.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct RegistryKey {
    state_key: String,
    provider_kind: String,
    feature_key: String,
}

impl RegistryKey {
    /// Whether this version is recorded under the kind `current_kind` resolves
    /// for its lane. Never for the empty kind.
    fn is_owned_under<'k>(&self, current_kind: impl Fn(&str) -> &'k str) -> bool {
        !self.provider_kind.is_empty() && self.provider_kind == current_kind(&self.state_key)
    }

    /// Whether a negative under this key is recovered only by the free
    /// token-count re-check under `table`.
    fn recheck_owned(&self, table: crate::router::FieldRepairTable) -> bool {
        crate::router::negative_recovers_only_by_recheck(
            table,
            &self.state_key,
            &self.feature_key,
            &self.provider_kind,
        )
    }
}

/// Which side of the capability-truth ledger a resident entry records: a
/// positive confirmed by structural detection, or a learned negative.
///
/// The discriminator is what a phase alone cannot express: an `F3` entry
/// is a positive-detection phase on BOTH sides -- a VerifiedWorking
/// positive AND an inferred suspect-absence negative both carry `F3` --
/// so the read-model verdict is derived from this discriminator plus the
/// phase, mirroring [`Verdict::from_parts`]: `Verified` maps to
/// `VerifiedWorking`, `Negative` to `LearnedBroken(phase)`. Snapshot and
/// export carry it so a reader reconstructs the verdict without a second
/// registry lookup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryVerdict {
    /// A capability confirmed working by positive detection. Constructed
    /// only by the positive-admission path.
    Verified,
    /// A learned negative, attributed to the entry's [`FailurePhase`].
    Negative,
}

/// A single resident entry -- a VerifiedWorking positive or a learned
/// negative, discriminated by [`EntryVerdict`]. Private storage
/// representation; callers see [`LearnedRegistryEntry`] (snapshot) or
/// [`ExportedEntry`] (carry-over).
#[derive(Debug, Clone)]
struct LearnedEntry {
    /// The mutation that produced this version of the entry, from the
    /// registry's monotonic sequence.
    ///
    /// What a generation cannot express: a reload advances the generation for
    /// every key at once, while a purge-and-relearn of ONE key happens entirely
    /// inside one generation. So an event queued before a purge and an event from
    /// a genuine relearn after it are indistinguishable by generation alone --
    /// and the writer has to reject the first while accepting the second. The
    /// incarnation is the discriminator, and it is also the identity a purge
    /// finalizes against: removing a key whose incarnation moved would delete
    /// state the operator never saw.
    incarnation: u64,
    /// Which side of the ledger this entry records. A `Verified` positive
    /// never decays, never claims a re-probe slot, and routes nothing;
    /// a `Negative` runs the full decay / re-probe / backoff machinery.
    verdict: EntryVerdict,
    signal: SignalTier,
    observations: u32,
    first_seen: Instant,
    last_seen: Instant,
    expires_at: Instant,
    /// The re-probe claim currently holding this entry's single slot.
    ///
    /// An identity rather than a flag: an expiry or a replacement drops the
    /// claim, a later request claims again, and the earlier holder's release
    /// must then leave the later claim alone.
    claim: Option<ProbeClaimId>,
    consecutive_failed_probes: u32,
    /// The detection phase that attributed this entry. For a negative this
    /// is F1/F2/F3; for a `Verified` positive it is always F3 (the
    /// positive-detection phase). Threaded through every contract surface;
    /// the derived read-model verdict reads it together with `verdict`.
    phase: FailurePhase,
    /// Whether the evidence came from live traffic or an out-of-band probe.
    source: EvidenceSource,
    /// The pinned observation-evidence token this entry was admitted on, when
    /// its verdict carries one (`verified` / `suspect` always do; `broken`
    /// never does).
    ///
    /// Held because the warm rebuild REQUIRES a recognized class for those
    /// verdicts and fails closed without one: an entry re-appended to the
    /// ledger without its class is skipped on the next boot, so dropping it
    /// here would silently evict the verdict rather than merely lose forensic
    /// detail.
    evidence_class: Option<String>,
}

/// Whether a negative detected in `phase` from `source` is advisory only: a
/// live F3 suspicion is shown but routes nothing until a probe settles it.
/// The one advisory rule: the registry's routing decision and the
/// precedence resolution both read it.
pub const fn negative_is_advisory(phase: FailurePhase, source: EvidenceSource) -> bool {
    matches!((phase, source), (FailurePhase::F3, EvidenceSource::Live))
}

/// Whether an entry with this signal tier and observation count acts: a
/// self-identifying signal on one observation, an inferred one only once
/// corroborated.
pub const fn signal_acts(signal: SignalTier, observations: u32) -> bool {
    matches!(signal, SignalTier::SelfIdentifying) || observations >= 2
}

impl LearnedEntry {
    /// Whether a settlement carrying `release` speaks for the re-probe that
    /// holds this entry's slot.
    fn is_held_under(&self, release: ClaimRelease) -> bool {
        match release {
            ClaimRelease::Held(id) => self.claim == Some(id),
            ClaimRelease::Any => true,
        }
    }

    /// Free the re-probe slot when `release` may release the claim holding it.
    fn release_claim(&mut self, release: ClaimRelease) {
        if self.is_held_under(release) {
            self.claim = None;
        }
    }

    /// A self-identifying signal acts on one observation; an inferred
    /// signal needs corroboration (two observations). A `Verified` positive
    /// is always self-identifying, so it acts on its single observation.
    const fn is_acting(&self) -> bool {
        signal_acts(self.signal, self.observations)
    }

    /// The negative is due for a re-probe under [`negative_lapsed`]. A
    /// `Verified` positive never decays within a revision, so it is never
    /// expired -- it can never claim a re-probe slot.
    fn is_expired(&self, recheck_owned: bool, now: Instant) -> bool {
        matches!(self.verdict, EntryVerdict::Negative)
            && negative_lapsed(self.expires_at, recheck_owned, now)
    }

    /// Whether this entry, stored under `key`, has lapsed into a decay
    /// re-verification: [`Self::is_expired`], with a negative whose only
    /// recovery is the free token-count re-check held for
    /// [`RECHECK_BACKSTOP`] past its deadline. That re-check removes it only
    /// after its clear is acknowledged durable; an ordinary lapse would instead
    /// admit it as a generic re-probe (or a reactive repair slot) and let any
    /// ordinary success clear it with no durable acknowledgement.
    fn has_lapsed(
        &self,
        table: crate::router::FieldRepairTable,
        key: &RegistryKey,
        now: Instant,
    ) -> bool {
        // Re-check ownership costs a table lookup and a state-key parse, so
        // it is read only for a negative already past its decay deadline:
        // before that, neither lapse rule fires.
        if !self.is_expired(false, now) {
            return false;
        }
        self.is_expired(key.recheck_owned(table), now)
    }

    /// The routing decision for this entry when it `is_acting`, keyed on
    /// (verdict, phase, source):
    ///
    /// - `Verified` -> `Allow` (a positive routes nothing);
    /// - `Negative` F3 + Live -> `Allow` (advisory-only: visible in the
    ///   snapshot for the status surface, but it routes nothing on its own
    ///   -- a probe settles it);
    /// - every other negative (F1/F2 live, and the F3 + Probe authority a
    ///   later probe pass owns) -> `RouteAway`, carrying its phase to the
    ///   strip site so no second registry lookup is needed.
    const fn acting_decision(&self) -> RoutingDecision {
        match self.verdict {
            EntryVerdict::Verified => RoutingDecision::Allow,
            EntryVerdict::Negative if negative_is_advisory(self.phase, self.source) => {
                RoutingDecision::Allow
            }
            EntryVerdict::Negative => RoutingDecision::RouteAway {
                signal: self.signal,
                phase: self.phase,
            },
        }
    }

    /// Whether this entry is a negative that acts and routes its target away.
    const fn restricts_routing(&self) -> bool {
        self.is_acting() && matches!(self.acting_decision(), RoutingDecision::RouteAway { .. })
    }

    /// The derived read-model verdict, mirroring [`Verdict::from_parts`]:
    /// a `Verified` entry is `VerifiedWorking`; a `Negative` is
    /// `LearnedBroken(phase)`.
    const fn read_verdict(&self) -> Verdict {
        match self.verdict {
            EntryVerdict::Verified => Verdict::VerifiedWorking,
            EntryVerdict::Negative => Verdict::LearnedBroken(self.phase),
        }
    }
}

/// Outcome of [`LearnedCapabilityRegistry::observe`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObserveOutcome {
    /// An inferred first (or window-reset) observation: stored, but not
    /// yet acting -- it awaits a confirming second observation.
    Pending,
    /// The entry is acting after this observation (self-identifying
    /// immediately; inferred on the confirming second observation within
    /// the window).
    Acting,
    /// Nothing was stored: a learned negative with routing authority owns the
    /// key and the observation is advisory only ([`negative_is_advisory`]).
    /// The resident entry, its re-check deadline included, is as it was; a
    /// guarded write still stamps it with the incarnation it reserved.
    SuppressedByNegative,
    /// Nothing was stored: the key is a new beta flag on a lane already at
    /// [`MAX_BETA_ENTRIES_PER_LANE`] whose every resident beta entry is leased.
    Refused,
}

/// Outcome of [`LearnedCapabilityRegistry::observe_positive`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PositiveOutcome {
    /// A verdict transition: a fresh VerifiedWorking entry now acts for a key
    /// that held none. The ledger needs a row for this one -- a warm rebuild
    /// restates the positive from it.
    Recorded,
    /// A same-verdict refresh of a resident VerifiedWorking entry: its
    /// observation count and `last_seen` advanced, and the verdict did not
    /// change. Restates nothing a replay needs, so it is not persisted.
    Refreshed,
    /// A learned negative owns the key; the passive positive is a no-op.
    /// The negative's decay / re-probe lifecycle owns clearing -- a passive
    /// positive never clears a resident negative.
    SuppressedByNegative,
    /// Nothing was stored: for the reason [`ObserveOutcome::Refused`] gives,
    /// or, on a door that returns no [`GenerationOutcome`], because the key is
    /// or normalizes into the envelope-field namespace.
    Refused,
}

/// Dispatch-path decision for a `(target, feature)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoutingDecision {
    /// No acting learned negative applies; route to this target normally.
    Allow,
    /// An acting learned negative applies; route away from this target,
    /// carrying the detection phase so the strip site reads it directly
    /// without a second registry lookup.
    RouteAway {
        /// Signal tier of the negative that is acting.
        signal: SignalTier,
        /// Detection phase that attributed it, read directly by the strip site.
        phase: FailurePhase,
    },
    /// The negative's decay lapsed and this caller claimed the single
    /// re-probe slot: route to the target and report the result with
    /// [`LearnedCapabilityRegistry::record_probe_outcome`]. Concurrent
    /// callers keep routing away until the probe settles.
    ProbeAdmitted,
}

/// The identity of one granted re-probe claim, minted under the guard that
/// grants it and presented by whatever settles or releases that probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProbeClaimId(u64);

impl ProbeClaimId {
    /// An id no registry mints, for fixtures that arm a settlement over an
    /// entry no read claimed.
    #[cfg(test)]
    pub(crate) const fn unheld_for_tests() -> Self {
        Self(0)
    }
}

/// Which claim a probe settlement may release, and a refusal settle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClaimRelease {
    /// Only the claim with this id; a claim granted since is left held.
    Held(ProbeClaimId),
    /// Whatever claim is held: the id-less public settlement doors.
    Any,
}

/// One generation-guarded read of a lane's learned verdict on a beta flag or
/// a request feature key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BetaLaneReading {
    /// An acting negative applies: withhold the flag, or strip / route away
    /// from the feature.
    ActingNegative {
        /// Detection phase that attributed the negative; the feature filter's
        /// strip-vs-route-away choice reads it.
        phase: FailurePhase,
        /// Signal tier of the negative: only a self-identifying one can
        /// exclude a capability from every lane.
        tier: SignalTier,
        /// Where the negative's evidence came from.
        source: EvidenceSource,
    },
    /// A lapsed negative's single re-probe slot was claimed by this read.
    ProbeAdmitted {
        /// Where the lapsed negative's evidence came from.
        source: EvidenceSource,
        /// The claim this read was granted; its settlement presents it.
        claim: ProbeClaimId,
    },
    /// A lapsed negative whose re-probe slot is free, read under
    /// [`ProbeClaim::Peek`]: the slot was left unclaimed for a later
    /// claiming read.
    ProbeFree {
        /// Where the lapsed negative's evidence came from.
        source: EvidenceSource,
    },
    /// A verified-working positive owns the key.
    VerifiedPositive {
        /// Where the positive's evidence came from.
        source: EvidenceSource,
    },
    /// Nothing the lane acts on.
    NoVerdict,
}

/// Whether a [`LearnedCapabilityRegistry::beta_reading_in_generation`] read
/// may claim a lapsed negative's re-probe slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeClaim {
    /// Claim the slot when the negative has lapsed and nobody holds it.
    Claim,
    /// Never claim: a lapsed negative reads as still acting.
    Forgo,
    /// Never claim, but tell a free slot from a held one: a lapsed negative
    /// whose slot is free reads [`BetaLaneReading::ProbeFree`], and one whose
    /// slot another request holds reads as still acting.
    Peek,
}

/// Non-claiming view of the resident negative for a key.
///
/// The read-only counterpart to
/// `LearnedCapabilityRegistry::acting_negative_for`: it never claims the
/// re-probe slot, so a caller that runs its own admission discipline (the
/// reasoning-replay lifecycle's single-flight) reads the decay state
/// without mutating it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NegativeState {
    /// No acting learned negative applies: nothing resident, a pending
    /// (uncorroborated) observation, or a VerifiedWorking positive.
    Absent,
    /// An acting negative inside its decay window.
    Acting,
    /// An acting negative whose decay window has lapsed: due for exactly
    /// one re-verification.
    Lapsed,
}

/// Result of a re-probe dispatch, reported to settle the in-flight slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeOutcome {
    /// The probe succeeded (2xx): the negative is stale; clear the entry.
    Success,
    /// The probe hit the SAME capability rejection again: refresh with
    /// capped geometric backoff and keep acting.
    SameCapabilityRejection,
    /// The probe hit some OTHER error (network, 5xx): a transient must not
    /// clear a valid negative; release the slot and leave the entry
    /// expired so the next request re-probes.
    OtherError,
}

/// Snapshot row -- the shape the status and doctor surfaces consume.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LearnedRegistryEntry {
    /// The serialized learned lane (`provider_entry#upstream`) this entry
    /// applies to.
    pub state_key: String,
    /// The capability feature key this entry records.
    pub feature_key: String,
    /// The derived read-model verdict: `VerifiedWorking` for a positive,
    /// `LearnedBroken(phase)` for a negative. Derived at read from the
    /// entry's discriminator, consistent with [`Verdict::from_parts`].
    pub verdict: Verdict,
    /// The signal tier of the entry.
    pub signal_tier: SignalTier,
    /// How many observations have accrued.
    pub observations: u32,
    /// When the entry was first observed.
    pub first_seen: Instant,
    /// When the entry was most recently observed.
    pub last_seen: Instant,
    /// When the negative's decay window lapses. For a VerifiedWorking
    /// positive this carries no decay meaning (a positive never decays);
    /// read the `verdict` discriminator, not this field, to tell them apart.
    pub expires_at: Instant,
    /// The pinned observation-evidence token, when the verdict carries one.
    pub evidence_class: Option<String>,
    /// The detection phase that attributed this entry.
    pub phase: FailurePhase,
    /// Whether the evidence came from live traffic or an out-of-band probe.
    pub source: EvidenceSource,
    /// Whether the entry's key is one the free token-count re-check owns, so
    /// a negative lapses [`RECHECK_BACKSTOP`] after `expires_at` rather than
    /// at it.
    pub recheck_owned: bool,
    /// The value the verdict applies, read for the exact incarnation this row
    /// was captured at. `None` out of the registry, which holds no values, and
    /// for every row whose repair row writes none (a drop, a catalog key).
    pub value: Option<VerdictValue>,
}

/// A snapshot row together with the provider kind of the write that created
/// the entry: its owner.
///
/// Kept apart from [`LearnedRegistryEntry`] so that contract shape stays
/// fixed. Every caller that decides or restates ownership reads the kind
/// here rather than resolving it from a config: the config in hand may not
/// be the one the entry was written under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedLearnedEntry {
    /// The entry in the fixed snapshot shape.
    pub entry: LearnedRegistryEntry,
    /// The provider kind the entry was written under; empty when the writer
    /// had none.
    pub provider_kind: String,
    /// The incarnation of the entry this row was read from: what a value
    /// recorded for that exact lifecycle is looked up by.
    pub incarnation: u64,
}

impl RecordedLearnedEntry {
    /// Whether the entry's row in `table` writes a value: no drop does, and no
    /// catalog key.
    pub(crate) fn writes_value(&self, table: crate::router::FieldRepairTable) -> bool {
        crate::router::value_slot_for_capability(table, &self.entry.feature_key).is_some()
    }

    /// The row carrying `stored`, the value recorded for its incarnation, if it
    /// [writes one](Self::writes_value); else carrying none.
    pub(crate) fn with_stored_value(
        self,
        table: crate::router::FieldRepairTable,
        stored: Option<VerdictValue>,
    ) -> Self {
        let value = stored.filter(|_| self.writes_value(table));
        Self {
            entry: LearnedRegistryEntry {
                value,
                ..self.entry
            },
            ..self
        }
    }

    /// The row in the surface shape. Its `value` is `None` out of the
    /// registry, which holds no values; it carries one only when attached
    /// first, as `Router::with_restated_value` does for this row's
    /// incarnation.
    #[must_use]
    pub fn into_entry(self) -> LearnedRegistryEntry {
        self.entry
    }
}

/// One row of [`LearnedCapabilityRegistry::owned_snapshot_with_standing`].
pub struct StandingRow {
    pub recorded: RecordedLearnedEntry,
    /// Whether it is a field verdict that acts, as
    /// [`LearnedCapabilityRegistry::field_acting_incarnations`] decides it.
    pub acts: bool,
    /// Whether a request holds the entry's re-probe slot.
    pub is_claimed: bool,
}

/// One cleared seed cell: a `beta:` key on a lane whose shipped seed no longer
/// withholds the flag. See [`LearnedCapabilityRegistry::seed_clear_snapshot`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct SeedClearMarker {
    /// The serialized learned lane (`provider_entry#upstream`).
    pub state_key: String,
    /// The provider kind the clear was recorded under.
    pub provider_kind: String,
    /// The normalized `beta:<flag>` capability key.
    pub feature_key: String,
}

/// The incarnation and PROVENANCE of one currently-acting field-namespace
/// entry, read out of a single guarded acquisition. See
/// [`LearnedCapabilityRegistry::field_acting_facts_in_generation`].
///
/// The fields travel together because they describe one lifecycle: an
/// incarnation number paired with another lifecycle's tier, phase or source
/// would attribute a rewrite to evidence that never authorized it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[expect(
    clippy::redundant_pub_crate,
    reason = "this module is private, so pub(crate) reads as redundant -- but \
              `field_verdict` names this type in its own guarded-read call, so the \
              visibility is load-bearing rather than cosmetic; `pub` would publish a \
              registry-internal shape as semver surface"
)]
pub(crate) struct FieldActingFacts {
    /// The acting entry's own incarnation.
    pub incarnation: u64,
    /// The attribution tier the entry was learned at.
    pub tier: SignalTier,
    /// The detection phase that attributed this verdict.
    pub phase: FailurePhase,
    /// Whether the evidence came from live traffic or an out-of-band probe.
    pub source: EvidenceSource,
}

/// The identity and incarnation-scoped facts a cold-rebuild canary seed
/// needs for one resident field-namespace entry. See
/// [`LearnedCapabilityRegistry::field_seed_snapshot`].
pub struct FieldSeedEntry {
    pub state_key: String,
    pub capability_key: String,
    /// The provider kind the entry was written under: the third component
    /// of its identity.
    pub provider_kind: String,
    pub incarnation: u64,
    pub observations: u32,
    /// Whether this entry currently routes traffic away from its target
    /// (a `RouteAway` acting decision), the seed condition for a canary
    /// due on the very next eligible request rather than a full cadence.
    pub acting: bool,
}

/// Full-fidelity entry for carrying the registry across a hot reload:
/// [`LearnedCapabilityRegistry::export_entries`] then
/// [`LearnedCapabilityRegistry::import_entries`] round-trips identically.
#[derive(Debug, Clone)]
pub struct ExportedEntry {
    pub state_key: String,
    pub feature_key: String,
    /// Which side of the ledger this entry records. Carried at full
    /// fidelity so the import round-trip reconstructs the identical entry.
    pub verdict: EntryVerdict,
    pub signal: SignalTier,
    pub observations: u32,
    pub first_seen: Instant,
    pub last_seen: Instant,
    pub expires_at: Instant,
    pub phase: FailurePhase,
    pub source: EvidenceSource,
    // Populated on export for test observation; import intentionally
    // discards it (a probe slot cannot carry across a hot reload).
    #[cfg_attr(not(test), allow(dead_code))]
    pub in_flight: bool,
    pub consecutive_failed_probes: u32,
    /// The pinned observation-evidence token, when the verdict carries one.
    /// Round-tripped at full fidelity: the warm rebuild fails closed on a
    /// `verified` / `suspect` row without a recognized class, so losing it
    /// across a carry-over would evict the entry at the next boot.
    pub evidence_class: Option<String>,
    /// The provider kind the entry was written under: the third component of
    /// its identity, so an entry imported under one kind is never read or
    /// written by a reader of another.
    pub provider_kind: String,
}

/// In-memory, interior-locked learned-capability store. Mutated through
/// `&self`; held behind an `Arc` on the router.
pub struct LearnedCapabilityRegistry {
    entries: RwLock<BTreeMap<RegistryKey, LearnedEntry>>,
    /// Hot-reloadable tempo and capacity.
    ///
    /// Behind the same lock as `entries` rather than immutable fields,
    /// because this registry now OUTLIVES the Router generation that built
    /// it: one shared instance spans reloads, so a reload that changes the
    /// `[capability]` knobs has no other way to apply them. Immutable fields
    /// would silently pin the operator's tuning to whenever the daemon last
    /// restarted.
    tuning: RwLock<RegistryTuning>,
    /// The ACTIVE router generation.
    ///
    /// One registry is shared across Router generations, so an operation can
    /// arrive from a Router that has already been replaced. No learned fact is
    /// catalog-scoped, so the generation refuses nothing by age: it is the
    /// persistence boundary an operation's events are stamped with -- see
    /// [`LearnedCapabilityRegistry::generation`].
    ///
    /// # Lock order (the ONE order every path uses)
    ///
    /// `generation` -> `learning_lifetime` -> `pending_generation` -> `entries`
    /// -> `purge_leases` -> `seed_clears` -> `tuning`. `address_marks` is a leaf
    /// taken only with `entries` held.
    ///
    /// Every generation-validated operation acquires `generation` FIRST and holds
    /// it across the `entries` work, so validation and the operation it guards
    /// are one atomic step and a boundary transition cannot land between them.
    /// `commit_boundary_transition` takes the same locks in the same order, which
    /// is what makes the pairing deadlock-free.
    ///
    /// A path that needs only a subset still takes what it needs in this
    /// sequence -- notably `effective_persistence_generation`, which reads
    /// `generation` before `pending_generation` even though it wants the latter.
    /// Reversing that pair was a live deadlock against
    /// `commit_boundary_transition`, which write-locks both. No path takes any
    /// two of these in reverse.
    ///
    /// `learning_lifetime` is read directly after `generation` by every stamped
    /// teaching operation and written only by [`Self::close_learning_lifetime`]
    /// and [`Self::begin_addresses`], which hold `generation` for WRITING first.
    /// That write excludes every guarded operation, so a teaching operation is
    /// either finished before the close or refused after it, never half of each.
    ///
    /// [`Self::with_open_admission`] holds `generation` for reading across its
    /// lifetime check and its callback, so a lock its callback takes nests
    /// directly under `generation`. Its one caller takes the field canary
    /// states mutex there. That mutex is never held while any registry lock is
    /// taken, and the callback takes no registry lock and never blocks or
    /// awaits.
    generation: RwLock<u64>,
    /// The current learning admission lifetime: what a [`LearningAdmission`]
    /// stamped on a router must still equal for its teaching to land.
    ///
    /// Distinct from `generation`, which is a persistence boundary and admits a
    /// catalog-independent key from any value. This one advances only when a
    /// router with learning disabled is published or a reload gives a provider
    /// entry another address, and never goes back, so every admission taken
    /// before that stays refused even after learning is turned on again.
    learning_lifetime: RwLock<u64>,
    /// The generation a boundary has ADMITTED but not yet committed, if any.
    ///
    /// Installed under the boundary cut before the guard is released, so from
    /// that instant a catalog-independent operation arriving through the
    /// still-published old Router is stamped with the PENDING generation. Its
    /// ledger event then sorts after the boundary being committed instead of
    /// being dropped as older than it -- which is what makes the observation
    /// survive rather than merely be accepted in memory.
    ///
    /// Rolled back atomically on boundary failure or shutdown abandonment, and
    /// promoted on commit. Held under the same `generation` lock so the pending
    /// value can never be read apart from the active one.
    pending_generation: RwLock<Option<BoundaryReceipt>>,
    /// Monotonic receipt counter. Incremented on every successful admission, so
    /// no two boundaries share a receipt even if they derive the same persistence
    /// generation (the ABA case after a rollback).
    next_receipt_id: RwLock<u64>,
    /// Keys with a PURGE LEASE open: an operator purge has captured the entry and
    /// is committing its durable clear.
    ///
    /// A purge cannot be atomic -- the removal is a memory mutation and the clear
    /// is a SQLite transaction that must not be awaited under a lock -- so the
    /// window between them is observable. The lease makes the key's state
    /// immovable for that window: a same-key observation, removal, or probe
    /// settlement is refused while it is open, so the capture the restore path
    /// holds cannot go stale and the finalize cannot remove state the operator
    /// never saw.
    ///
    /// Taken in the documented order AFTER `entries` (it is only ever acquired
    /// together with `entries`, never alone), so it introduces no new pair and
    /// cannot invert against a boundary transition. Per-key rather than
    /// registry-wide: one operator purge must not stall unrelated learning.
    purge_leases: Arc<RwLock<std::collections::HashSet<RegistryKey>>>,
    /// Beta keys whose shipped seed has been cleared, keyed like an entry.
    ///
    /// A marker is the in-memory image of a `cleared` ledger row for a `beta:`
    /// key: recorded wherever such a row is written or replayed, dropped when an
    /// acting learned negative for the same key lands (in memory and on replay
    /// alike, so the two agree). A revision boundary keeps every marker, as it
    /// keeps every entry.
    ///
    /// Kept apart from `entries` so a marker neither counts toward nor can be
    /// evicted by either capacity bound: evicting one would silently re-seed a
    /// flag an operator lifted. Bounded instead by `seed_scope`: only a seeded
    /// cell is ever marked, so the set holds at most one marker per seeded flag
    /// per lane and kind.
    ///
    /// A leaf in the documented order: held only for the insert, remove or read
    /// itself, never while acquiring another lock.
    seed_clears: RwLock<BTreeSet<RegistryKey>>,
    /// The seed whose cells may carry a marker. Empty until the owner installs
    /// one, so a bare registry records none. A leaf, like `seed_clears`, and
    /// never held while taking it.
    seed_scope: RwLock<BetaSeedScope>,
    /// Monotonic incarnation sequence, shared by every key.
    ///
    /// ONE sequence rather than a per-key counter: a consumer comparing two
    /// events has to order them without knowing whether they name the same key,
    /// and per-key counters would collide on equal values across keys. Allocated
    /// under the same guard as the mutation it stamps (see `guarded_keyed`), so
    /// the value and the state it describes cannot drift.
    ///
    /// Slots into the documented order AFTER `entries` -- it is only ever taken
    /// alongside it -- so it introduces no invertible pair.
    next_incarnation: RwLock<u64>,
    /// Per provider entry whose address changed in this process: the highest
    /// incarnation of anything learned before that. A purge that reserved
    /// before the change and settles after it is recognized by it.
    address_marks: RwLock<BTreeMap<String, u64>>,
    /// Incarnation allocations that failed because the sequence was exhausted.
    ///
    /// Zero on every realistic run (the space outlives the process by centuries
    /// at one mutation per nanosecond), so a nonzero value means the counter is
    /// being driven by something other than real traffic.
    exhausted_incarnations: std::sync::atomic::AtomicU64,
    /// The last re-probe claim id minted. Advanced only with `entries` held
    /// for writing, by the read that grants the claim.
    last_probe_claim: std::sync::atomic::AtomicU64,
    /// Test-only hook fired between generation validation and the entries
    /// operation, to prove the two are ATOMIC.
    ///
    /// Under the single-acquisition shape a competing boundary cannot make
    /// progress here -- it blocks on the held generation lock -- so a hook that
    /// advances the generation simply waits. A check-then-lock shape would let
    /// it through, which is the window being tested.
    #[cfg(test)]
    #[allow(clippy::type_complexity)]
    pause_hook: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
    /// Test-only hook fired from INSIDE the guarded operation, carrying the
    /// generation active at that moment. Lets a test assert the operation ran
    /// under the generation it validated against -- the property a
    /// check-then-lock shape breaks, independently of which locks the inner
    /// operation re-takes.
    #[cfg(test)]
    #[allow(clippy::type_complexity)]
    probe_hook: Mutex<Option<Box<dyn Fn(u64) + Send + Sync>>>,
    /// Test-only hook fired immediately AFTER each named lock is acquired,
    /// carrying that lock's name.
    ///
    /// Exists so an ordering test can synchronize on the precise acquisition
    /// point instead of sleeping: a sleep-based fixture passes whenever the
    /// timing happens to work out, which is exactly the shape that made the
    /// earlier lock-order tests non-discriminating. A hook lets the test block a
    /// thread between two acquisitions deterministically.
    #[cfg(test)]
    #[allow(clippy::type_complexity)]
    acquire_hook: Mutex<Option<Box<dyn Fn(&'static str) + Send + Sync>>>,
    /// How many snapshot reads this registry has served; see
    /// [`Self::snapshot_reads`].
    ///
    /// The one-read contract's executable half -- see [`Self::note_snapshot_read`].
    /// A relaxed-free `SeqCst` counter costs one increment per snapshot, which is a
    /// read a status poll makes a handful of times.
    ///
    /// GATED to test/`test-utils` builds rather than carried unread in release: the
    /// counter's only reader is the one-read contract's own assertion, so a release
    /// build would pay an atomic increment per snapshot for a value nothing can
    /// observe -- and `-D warnings` is right to flag it.
    #[cfg(any(test, feature = "test-utils"))]
    snapshot_reads: std::sync::atomic::AtomicUsize,
    /// The closed field-repair table the lapse rule and boot replay read, when
    /// one other than the default was installed. Shared by every Router
    /// generation attached to this registry, so a reload keeps the table its
    /// predecessor ran with. Lock-free and outside the lock order below: set at
    /// most once, and the first read fixes the default if nothing was set.
    field_repair_table: std::sync::OnceLock<crate::router::FieldRepairTable>,
    /// Test-only hook fired by `observe_in_generation_with_observations`
    /// itself, AFTER its own `guarded_for` call has returned (every lock it
    /// took already released) and BEFORE the outcome goes back to the
    /// caller.
    ///
    /// Unlike `pause_hook`/`probe_hook`, which fire while locks are held and so
    /// need a spawned sibling thread to exercise safely, this point is
    /// lock-free: a test closure may call back into the registry directly to
    /// run a sibling mutation on the same key, proving the caller's emitted
    /// event carries its OWN captured count rather than a value re-read after
    /// a sibling changed it. One-shot: firing takes the closure out of the
    /// mutex rather than reading a reference to it, so a sibling mutation the
    /// hook triggers -- which re-enters this same method on the same thread
    /// -- finds nothing installed and does not re-fire it (`parking_lot::Mutex`
    /// is not reentrant, so holding the guard across the call would
    /// self-deadlock on that nested acquisition too).
    #[cfg(test)]
    #[allow(clippy::type_complexity)]
    post_observe_hook: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
}

impl std::fmt::Debug for LearnedCapabilityRegistry {
    /// Hand-rolled because the test-only hooks are boxed closures, which cannot
    /// derive `Debug`. Reports the observable state a reader wants (size,
    /// generation, tuning) and never the hooks.
    ///
    /// Every value is SNAPSHOTTED first, in the documented
    /// `generation -> pending_generation -> entries -> tuning` order, and every
    /// guard is dropped before the formatter runs. Reading them inline inside
    /// `debug_struct` took `entries` before `generation` and held both across the
    /// builder -- the reverse of the order every other path uses, and so a cycle
    /// against `commit_boundary_transition`, which takes them in order for
    /// writing. A `Debug` on a shared registry is reachable from any tracing or
    /// panic path, which makes an inverted acquisition there especially easy to
    /// trip and especially hard to attribute.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (generation, pending, entries, tuning) = {
            let generation = self.generation.read();
            self.note_acquired("generation");
            let pending = self.pending_generation.read();
            self.note_acquired("pending_generation");
            let entries = self.entries.read();
            self.note_acquired("entries");
            let tuning = self.tuning.read();
            self.note_acquired("tuning");
            (*generation, *pending, entries.len(), *tuning)
        };
        f.debug_struct("LearnedCapabilityRegistry")
            .field("entries", &entries)
            .field("generation", &generation)
            .field("pending_generation", &pending)
            .field("tuning", &tuning)
            .finish()
    }
}

/// An opaque, non-reused boundary receipt.
///
/// Every admitted boundary gets a receipt that is unique for the lifetime of the
/// registry, so a rolled-back boundary's receipt can never match a later one
/// that happens to derive the same persistence generation. The receipt counter is
/// monotonic and separate from the persistence generation: the generation may
/// reappear after a rollback, but the receipt never does.
///
/// `Copy + Eq` so it can be carried on the `AdmittedBoundary` and compared at
/// settlement cheaply. `#[must_use]` because silently discarding a receipt
/// instead of settling it would leave the pending slot occupied, blocking every
/// later boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use = "a boundary receipt must be settled (committed or rolled back)"]
pub struct BoundaryReceipt {
    /// The persistence generation this boundary establishes.
    generation: u64,
    /// An opaque, monotonic, non-reused identifier.
    id: u64,
}

/// The result of asking for a boundary cut.
///
/// Four outcomes, because the caller acts differently on each and collapsing any
/// two loses information it needs.
#[derive(Debug)]
#[must_use = "a Taken cut must be settled (committed or rolled back); \
              a Rejected/Busy/Exhausted cut must not be silently ignored"]
pub enum BoundaryCut<T> {
    /// The cut was taken. Carries the closure's outcome and the generation this
    /// boundary establishes -- the receipt that must be presented at settlement.
    Taken {
        /// The submit closure's own result.
        outcome: T,
        /// The opaque receipt that must be presented at settlement.
        receipt: BoundaryReceipt,
    },
    /// A boundary is ALREADY admitted and unsettled, so this one is refused.
    ///
    /// Exactly one boundary may be in flight: two would each stamp events with
    /// their own generation while only one can be promoted, so the loser's events
    /// are dropped by the writer as older than the winner's boundary. Refusing is
    /// the only outcome that cannot silently lose a verdict. Carries the
    /// in-flight generation for the diagnostic.
    Busy {
        /// The already-admitted generation this cut yielded to.
        in_flight: u64,
    },
    /// The generation counter cannot advance: it is at `u64::MAX`.
    ///
    /// Refused BEFORE any batch submission, prune, or state change, so an
    /// exhausted counter degrades to "no more boundaries" rather than to a
    /// wrapped generation that would make every later event compare wrongly.
    Exhausted,
    /// The submit closure ran but reported that admission FAILED (the batch was
    /// not queued). No receipt was allocated, no pending state was installed, and
    /// the caller has NO settlement obligation.
    ///
    /// `Taken` exists ONLY when the batch was admitted, because a receipt without
    /// a queued batch would leave the pending slot occupied with nothing to settle
    /// it. Moving the receipt allocation after the admission check is what
    /// prevents that: a refused admission never consumes a receipt ID.
    Rejected {
        /// The submit closure's own result, so the caller can log the refusal
        /// reason without re-deriving it.
        outcome: T,
    },
}

impl BoundaryReceipt {
    /// The persistence generation this boundary establishes.
    ///
    /// The only public surface: the CLI needs it to stamp the tombstone row and
    /// for diagnostic fields. Everything else about the receipt is opaque.
    pub const fn generation(&self) -> u64 {
        self.generation
    }
}

/// The result of settling an admitted boundary.
///
/// A settlement presents the generation it was admitted at; a value that no
/// longer matches the pending slot belongs to a boundary that has already been
/// settled, so applying it would promote or clear state belonging to a different
/// one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use = "a StaleReceipt must not be silently ignored"]
pub enum BoundarySettlement {
    /// The receipt matched: the generation was promoted. No entry is removed:
    /// no key is catalog-scoped.
    Applied {
        /// The generation now active.
        generation: u64,
        /// Entries the boundary removed; always 0.
        pruned: usize,
    },
    /// The receipt did not match the pending slot. Nothing changed.
    StaleReceipt,
}

/// An open PURGE LEASE: one key reserved, its resident entry captured, and the
/// effective generation the removal will be stamped with.
///
/// Holding one is a settlement OBLIGATION. Finalize removes the entry; restore
/// puts the capture back unchanged. Dropping it without settling restores, which
/// is the safe default for an abandoned handler: the ledger still holds the
/// negative, so clearing memory alone would disagree with it until the next boot.
///
/// The captured entry is the exact resident value, not a re-read: the restore
/// path needs the original observation count and decay clock, or a failed purge
/// would itself be destructive (an entry restored with a reset clock acts for a
/// fresh window; one restored with a lower count can fall below its acting
/// threshold).
#[derive(Debug)]
#[must_use = "a purge lease must be finalized, restored, or deliberately dropped"]
pub struct PurgeLease {
    /// The incarnation of the captured entry -- the identity the finalize
    /// matches against and the floor the durable clear records.
    incarnation: u64,
    key: RegistryKey,
    /// The entry as it was at capture time, for the audit record and for proving
    /// the entry did not change under the lease. Informational: the entry itself
    /// stays in the map, so nothing is reconstructed from this.
    captured: Option<LearnedEntry>,
    /// The registry's closed field-repair table, which the captured entry's
    /// snapshot shape reads its re-check ownership from.
    field_repair_table: crate::router::FieldRepairTable,
    /// The generation selected under the same guard as the capture.
    generation: u64,
    /// Back-reference used only to release the lease.
    ///
    /// The lease needs no entries handle: prepare LEAVES the entry resident, so
    /// "restore" is a pure release and there is nothing to put back. That is what
    /// makes the failure path trivially correct -- the entry never moved, so it
    /// cannot be restored wrongly.
    leases: Arc<RwLock<std::collections::HashSet<RegistryKey>>>,
    /// Cleared once the caller settles explicitly, so `Drop` does not
    /// double-release.
    settled: bool,
}

impl PurgeLease {
    /// The effective generation the removal runs under. The caller stamps its
    /// durable clear with exactly this value.
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// The INCARNATION of the entry this lease captured.
    ///
    /// Two uses, and both need the captured value rather than a fresh read: the
    /// durable clear carries it so the writer can record it as this key's purge
    /// floor, and the finalize compares it to what is resident so a purge cannot
    /// delete state that changed after the operator approved the removal.
    pub const fn incarnation(&self) -> u64 {
        self.incarnation
    }

    /// The captured entry, in the fixed snapshot shape, for assertions and for
    /// the audit record.
    pub fn captured_entry(&self) -> Option<LearnedRegistryEntry> {
        self.captured.as_ref().map(|entry| {
            LearnedCapabilityRegistry::snapshot_row(self.field_repair_table, &self.key, entry)
        })
    }
}

impl Drop for PurgeLease {
    fn drop(&mut self) {
        if self.settled {
            return;
        }
        // Abandoned without settling -- a handler cancelled mid-commit. Release
        // the lease and remove nothing: the ledger still holds the negative, so
        // an entry that is still resident has to keep acting to agree with it.
        self.leases.write().remove(&self.key);
        tracing::warn!(
            "capability purge lease abandoned without settlement; the purge removed \
             nothing"
        );
    }
}

/// The outcome of asking to reserve a key for purge.
///
/// Four outcomes, and collapsing any two loses something the caller needs: a
/// refused stale purge is NOT the same answer as an absent entry (one says "ask
/// the current router", the other says "it is already gone"), and a busy key is
/// neither.
#[derive(Debug)]
#[must_use = "a Reserved preparation carries a settlement obligation"]
pub enum PurgePreparation {
    /// Reserved: the entry is captured and the key is leased.
    Reserved(PurgeLease),
    /// No such entry is resident. Nothing reserved, nothing to commit, and the
    /// caller answers a clean no-op.
    Absent,
    /// No entry is resident, but the key is a seeded beta cell the seed still
    /// withholds: the key is leased and the caller commits a `cleared` row
    /// before [`LearnedCapabilityRegistry::finalize_seed_lift`] records the
    /// marker. The lease captures no entry and carries a new incarnation.
    SeedLift(PurgeLease),
    /// Another purge holds the lease for this key.
    Busy,
    /// The purge was refused for the generation it arrived through. Never
    /// produced: no learned key is catalog-scoped, so a purge through a
    /// superseded Router is reserved like any other.
    Stale,
}

/// Hot-reloadable registry tempo and capacity.
#[derive(Debug, Clone, Copy)]
struct RegistryTuning {
    decay: Duration,
    inferred_window: Duration,
    max_entries: usize,
}

/// Whether an operation submitted against a router generation was applied to
/// the shared registry, or refused.
///
/// `Stale` is not an error: it is the learning barrier working. The caller
/// must then emit no ledger event and bump no metric, because the operation
/// comes from a Router whose learning has been closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GenerationOutcome<T> {
    /// Applied, carrying the inner outcome plus the EFFECTIVE persistence
    /// generation AND the incarnation the mutation produced.
    Applied {
        /// The operation's own result.
        value: T,
        /// The incarnation this mutation allocated, or the resident entry's for a
        /// read. Stamped on any event the caller derives, so a consumer can order
        /// two versions of the same key's truth.
        incarnation: u64,
        /// The generation any persistence metadata for this operation must be
        /// stamped with.
        ///
        /// Selected under the SAME guard as the read or mutation, never sampled
        /// before or after it. A separate read cannot be trusted: a boundary
        /// landing between the mutation and the sample would stamp the event
        /// with a generation that does not match the state it describes -- and a
        /// single request legitimately spans a boundary, so each event carries
        /// its own value rather than one request-wide figure.
        generation: u64,
    },
    /// Refused: the submitting Router may no longer teach (its learning
    /// admission is absent or belongs to a closed learning lifetime). A
    /// generation mismatch alone never refuses: no key is catalog-scoped.
    Stale,
    /// Refused: the incarnation sequence is exhausted.
    ///
    /// DISTINCT from every other refusal: nothing is wrong with the generation,
    /// the lease, or the request -- the process has run out of ordering space. The
    /// mutation did NOT happen (the value is reserved before any entry is
    /// touched), so the caller emits no event and the registry is unchanged.
    Exhausted,
    /// Refused: an operator purge holds this key's lease.
    ///
    /// A REFUSAL, not a no-op result: the caller must emit no ledger event, bump
    /// no ordinary metric, and record no dedupe entry. Applying the mutation
    /// would refresh the entry the purge captured and is about to remove, so the
    /// operator would be told a purge succeeded on state that had since been
    /// relearned. The refusal lasts one SQLite transaction, and a later
    /// observation relearns normally -- which is the correct outcome for evidence
    /// that genuinely still holds.
    Reserved,
    /// Refused: the stored key would sit in the envelope-field namespace, which
    /// only the field-verdict entry points write. Nothing was touched and no
    /// incarnation was reserved, so the caller emits no event.
    FieldNamespace,
}

/// Whether a guarded operation produces a new version of a key's state.
///
/// Only a mutation consumes an incarnation. Kept explicit at the two internal
/// entry points rather than inferred, so a new operation has to say which it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Intent {
    /// Produces a new version: reserves and stamps an incarnation.
    Mutate,
    /// [`Self::Mutate`], except that an entry whose re-probe slot this claim
    /// does not hold is left at its version, as under [`Self::Read`].
    MutateHeld(ProbeClaimId),
    /// Produces no new version: reports the resident incarnation, consuming none.
    Read,
}

/// An applied mutation's result plus the metadata every consumer of it needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppliedMutation<T> {
    /// The operation's own result.
    pub value: T,
    /// The incarnation the mutation produced.
    pub incarnation: u64,
    /// The effective persistence generation it ran under.
    pub generation: u64,
}

/// The three components a learn write keys on, before normalization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LearnKey<'a> {
    /// The serialized learned lane the entry applies to.
    pub state_key: &'a str,
    /// The capability key as the caller spelled it; normalized per kind.
    pub feature_key_raw: &'a str,
    /// The provider kind the capability key normalizes under.
    pub provider_kind: &'a str,
}

impl<'a> LearnKey<'a> {
    /// The key a field verdict is stored under: its minted identity.
    pub(crate) fn field_verdict(key: &'a FieldVerdictKey) -> Self {
        Self {
            state_key: key.registry_key(),
            feature_key_raw: key.capability_key(),
            provider_kind: key.provider_kind(),
        }
    }

    fn registry_key(self) -> RegistryKey {
        LearnedCapabilityRegistry::make_key(
            self.state_key,
            self.feature_key_raw,
            self.provider_kind,
        )
    }
}

/// What one negative observation says about a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NegativeEvidence<'a> {
    /// How directly the failure named the capability.
    pub tier: SignalTier,
    /// The detection phase that attributed the failure.
    pub phase: FailurePhase,
    /// Live traffic or an out-of-band probe.
    pub source: EvidenceSource,
    /// The pinned observation-evidence token, when the verdict carries one.
    pub evidence_class: Option<&'a str>,
}

/// Whether a learn write is submitted on behalf of a router generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LearnGate {
    /// Validated against the generation barrier and refused under a purge
    /// lease, in the one critical section [`LearnedCapabilityRegistry::guarded_keyed`]
    /// holds.
    InGeneration(u64),
    /// [`Self::InGeneration`] at the admission's generation, additionally
    /// refused with [`LearningClosed`] once the admission's learning lifetime
    /// has been closed, inside the same critical section.
    Admitted(LearningAdmission),
    /// No generation to validate against (rebuild, replay, tests): takes the
    /// entries and lease locks directly and stamps no incarnation.
    Ungated,
}

/// What one positive (VerifiedWorking) observation says about a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PositiveEvidence<'a> {
    source: EvidenceSource,
    evidence_class: Option<&'a str>,
    order: PositiveOrder,
}

/// Where a positive sits relative to the resident entry it lands on, which
/// decides whether it may supersede a live advisory suspicion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PositiveOrder {
    /// Replayed in ledger append order: every resident entry was written by
    /// an earlier row, so the positive is later than all of them.
    Appended,
    /// Admitted when the incarnation high-water mark was this value: later
    /// than a resident entry stamped at or below it, older than one stamped
    /// after the work began.
    After(u64),
    /// Carries no ordering, so it is never shown to be later than anything.
    Unordered,
}

impl PositiveOrder {
    /// Whether a positive in this order is later than an entry stamped with
    /// `incarnation`.
    const fn is_later_than(self, incarnation: u64) -> bool {
        match self {
            Self::Appended => true,
            Self::After(origin) => incarnation <= origin,
            Self::Unordered => false,
        }
    }
}

/// An admitted beta re-probe the upstream accepted: replaces a resident
/// negative rather than being suppressed by it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct AcceptedBetaEvidence {
    source: EvidenceSource,
}

/// Whether a learn write's key is screened against the envelope-field
/// namespace before anything is locked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LearnTarget<'a> {
    /// A free-form key the caller named: refused with
    /// [`GenerationOutcome::FieldNamespace`] when it is, or normalizes into, a
    /// field-namespace key.
    Screened(LearnKey<'a>),
    /// Written as given: a minted field identity or a test plant.
    Unscreened(LearnKey<'a>),
}

impl<'a> LearnTarget<'a> {
    const fn key(self) -> LearnKey<'a> {
        match self {
            Self::Screened(key) | Self::Unscreened(key) => key,
        }
    }

    fn is_refused(self) -> bool {
        match self {
            Self::Screened(key) => {
                learned_key_enters_field_namespace(key.feature_key_raw, key.provider_kind)
            }
            Self::Unscreened(_) => false,
        }
    }
}

/// One kind of learn evidence: how it mutates a key's entry, on guards the
/// writer already holds.
trait LearnEvidence: Copy {
    type Outcome;

    fn apply(
        self,
        registry: &LearnedCapabilityRegistry,
        entries: &mut BTreeMap<RegistryKey, LearnedEntry>,
        leased: &std::collections::HashSet<RegistryKey>,
        key: &RegistryKey,
        now: Instant,
    ) -> Self::Outcome;
}

impl LearnEvidence for NegativeEvidence<'_> {
    type Outcome = ObserveOutcome;

    fn apply(
        self,
        registry: &LearnedCapabilityRegistry,
        entries: &mut BTreeMap<RegistryKey, LearnedEntry>,
        leased: &std::collections::HashSet<RegistryKey>,
        key: &RegistryKey,
        now: Instant,
    ) -> ObserveOutcome {
        registry.observe_in(entries, leased, key, self, now)
    }
}

impl LearnEvidence for PositiveEvidence<'_> {
    type Outcome = PositiveOutcome;

    fn apply(
        self,
        registry: &LearnedCapabilityRegistry,
        entries: &mut BTreeMap<RegistryKey, LearnedEntry>,
        leased: &std::collections::HashSet<RegistryKey>,
        key: &RegistryKey,
        now: Instant,
    ) -> PositiveOutcome {
        registry.observe_positive_in(entries, leased, key, self, now)
    }
}

impl LearnEvidence for AcceptedBetaEvidence {
    type Outcome = PositiveOutcome;

    fn apply(
        self,
        registry: &LearnedCapabilityRegistry,
        entries: &mut BTreeMap<RegistryKey, LearnedEntry>,
        leased: &std::collections::HashSet<RegistryKey>,
        key: &RegistryKey,
        now: Instant,
    ) -> PositiveOutcome {
        registry.accept_beta_in(entries, leased, key, self.source, now)
    }
}

/// The value of an ungated write whose key is not screened: neither refusal
/// a [`GenerationOutcome`] can carry is reachable from it.
fn unrefusable<T>(outcome: GenerationOutcome<(T, u32)>) -> T {
    match outcome {
        GenerationOutcome::Applied {
            value: (value, _), ..
        } => value,
        GenerationOutcome::Stale
        | GenerationOutcome::Reserved
        | GenerationOutcome::Exhausted
        | GenerationOutcome::FieldNamespace => {
            unreachable!("an ungated, unscreened learn write has no refusal path")
        }
    }
}

/// The value of an ungated, screened positive write: a field-namespace key is
/// [`PositiveOutcome::Refused`]; no other refusal is reachable without a gate.
fn screened_positive(outcome: GenerationOutcome<(PositiveOutcome, u32)>) -> PositiveOutcome {
    match outcome {
        GenerationOutcome::Applied {
            value: (value, _), ..
        } => value,
        GenerationOutcome::FieldNamespace => PositiveOutcome::Refused,
        GenerationOutcome::Stale | GenerationOutcome::Reserved | GenerationOutcome::Exhausted => {
            unreachable!("an ungated learn write has no generation, lease or sequence refusal")
        }
    }
}

impl<T> GenerationOutcome<T> {
    fn map_value<U>(self, f: impl FnOnce(T) -> U) -> GenerationOutcome<U> {
        match self {
            Self::Applied {
                value,
                incarnation,
                generation,
            } => GenerationOutcome::Applied {
                value: f(value),
                incarnation,
                generation,
            },
            Self::Stale => GenerationOutcome::Stale,
            Self::Reserved => GenerationOutcome::Reserved,
            Self::Exhausted => GenerationOutcome::Exhausted,
            Self::FieldNamespace => GenerationOutcome::FieldNamespace,
        }
    }
}

impl<T> GenerationOutcome<T> {
    /// The applied result with its metadata, or `None` for either refusal.
    pub fn applied(self) -> Option<AppliedMutation<T>> {
        match self {
            Self::Applied {
                value,
                incarnation,
                generation,
            } => Some(AppliedMutation {
                value,
                incarnation,
                generation,
            }),
            Self::Stale | Self::Reserved | Self::Exhausted | Self::FieldNamespace => None,
        }
    }

    /// The applied result alone, for a caller that needs no metadata.
    pub fn value(self) -> Option<T> {
        self.applied().map(|applied| applied.value)
    }

    /// Whether the operation was refused as stale.
    pub const fn is_stale(&self) -> bool {
        matches!(self, Self::Stale)
    }

    /// Whether a purge lease refused the operation.
    pub const fn is_reserved(&self) -> bool {
        matches!(self, Self::Reserved)
    }

    /// Whether the incarnation sequence was exhausted.
    pub const fn is_exhausted(&self) -> bool {
        matches!(self, Self::Exhausted)
    }
}

impl LearnedCapabilityRegistry {
    /// Build an empty registry. `decay` is how long a negative acts before
    /// lapsing into a single re-probe; `inferred_window` bounds how long a
    /// pending single-observation inferred signal waits for its
    /// confirming second observation; `max_entries` caps resident entries.
    pub fn new(decay: Duration, inferred_window: Duration, max_entries: usize) -> Self {
        Self {
            entries: RwLock::new(BTreeMap::new()),
            tuning: RwLock::new(RegistryTuning {
                decay,
                inferred_window,
                max_entries,
            }),
            // Generations are 1-based so that zero is never a valid live
            // generation: a default-constructed token cannot pass as current.
            generation: RwLock::new(1),
            learning_lifetime: RwLock::new(1),
            pending_generation: RwLock::new(None),
            next_receipt_id: RwLock::new(1),
            purge_leases: Arc::new(RwLock::new(std::collections::HashSet::new())),
            seed_clears: RwLock::new(BTreeSet::new()),
            seed_scope: RwLock::new(BetaSeedScope::EMPTY),
            next_incarnation: RwLock::new(0),
            address_marks: RwLock::new(BTreeMap::new()),
            exhausted_incarnations: std::sync::atomic::AtomicU64::new(0),
            last_probe_claim: std::sync::atomic::AtomicU64::new(0),
            #[cfg(test)]
            pause_hook: Mutex::new(None),
            #[cfg(test)]
            probe_hook: Mutex::new(None),
            #[cfg(test)]
            acquire_hook: Mutex::new(None),
            #[cfg(any(test, feature = "test-utils"))]
            snapshot_reads: std::sync::atomic::AtomicUsize::new(0),
            field_repair_table: std::sync::OnceLock::new(),
            #[cfg(test)]
            post_observe_hook: Mutex::new(None),
        }
    }

    /// Build the registry sized from the `[capability]` knobs: the decay and
    /// inferred-observation windows from the configured hours, the resident
    /// cap from `DEFAULT_MAX_ENTRIES`. Shared by the router constructor and
    /// the doctor's one-shot read-only ledger rebuild so both size an
    /// otherwise-bare registry identically.
    pub fn from_capability_config(capability: &crate::config::CapabilityConfig) -> Self {
        Self::new(
            Duration::from_hours(capability.decay_hours),
            Duration::from_hours(capability.inferred_window_hours),
            DEFAULT_MAX_ENTRIES,
        )
    }

    /// Record one learn observation for `(state_key, feature_key)`.
    /// Callers are responsible for one observation per request per target
    /// (dedupe upstream); this method treats each call as a distinct
    /// learn event.
    ///
    /// `None` when the stored key would sit in the envelope-field namespace:
    /// a field verdict is written only through the crate's field-verdict
    /// entries, which take the identity the field namespace minted rather
    /// than a free-form string.
    pub fn observe(
        &self,
        key: LearnKey<'_>,
        evidence: NegativeEvidence<'_>,
        now: Instant,
    ) -> Option<ObserveOutcome> {
        self.learn(
            LearnGate::Ungated,
            LearnTarget::Screened(key),
            evidence,
            now,
        )
        .value()
        .map(|(outcome, _)| outcome)
    }

    /// [`Self::observe`] for a field verdict, keyed by its minted identity.
    pub(crate) fn observe_field_verdict(
        &self,
        key: &FieldVerdictKey,
        evidence: NegativeEvidence<'_>,
        now: Instant,
    ) -> ObserveOutcome {
        let target = LearnTarget::Unscreened(LearnKey::field_verdict(key));
        unrefusable(self.learn(LearnGate::Ungated, target, evidence, now))
    }

    /// THE learn-store write: every observe door is a typed shim onto this.
    ///
    /// The namespace screen runs first, before any lock, so a refused key
    /// reserves no incarnation. Everything after it is one critical section:
    /// for a gated write, [`Self::guarded_keyed`] validates the generation,
    /// refuses a leased key, reserves the incarnation and runs the mutation
    /// with every guard held; the seed-clear lift happens inside the
    /// mutation; and the resulting observation count is captured inside the
    /// same closure. Reading the count after the guards drop would let a
    /// concurrent purge or sibling mutation report a count this write never
    /// produced.
    fn learn<E: LearnEvidence>(
        &self,
        gate: LearnGate,
        target: LearnTarget<'_>,
        evidence: E,
        now: Instant,
    ) -> GenerationOutcome<(E::Outcome, u32)> {
        self.learn_checked(gate, target, evidence, now)
            .unwrap_or(GenerationOutcome::Stale)
    }

    /// [`Self::learn`], reporting a closed learning lifetime as its own
    /// refusal. Only [`LearnGate::Admitted`] can produce it.
    fn learn_checked<E: LearnEvidence>(
        &self,
        gate: LearnGate,
        target: LearnTarget<'_>,
        evidence: E,
        now: Instant,
    ) -> Result<GenerationOutcome<(E::Outcome, u32)>, LearningClosed> {
        if target.is_refused() {
            return Ok(GenerationOutcome::FieldNamespace);
        }
        let learn_key = target.key();
        let key = learn_key.registry_key();
        let write = |entries: &mut BTreeMap<RegistryKey, LearnedEntry>,
                     leased: &std::collections::HashSet<RegistryKey>| {
            let outcome = evidence.apply(self, entries, leased, &key, now);
            let observations = entries.get(&key).map_or(0, |entry| entry.observations);
            (outcome, observations)
        };
        match gate {
            LearnGate::InGeneration(generation) => Ok(self.guarded_keyed(
                generation,
                Some(&key),
                Intent::Mutate,
                learn_key.feature_key_raw,
                write,
            )),
            LearnGate::Admitted(admission) => self.guarded_keyed_checked(
                admission.generation(),
                Some(admission.lifetime()),
                Some(&key),
                Intent::Mutate,
                learn_key.feature_key_raw,
                write,
            ),
            LearnGate::Ungated => {
                let mut entries = self.entries.write();
                let leased = self.purge_leases.read();
                let value = write(&mut entries, &leased);
                let incarnation = entries.get(&key).map_or(0, |entry| entry.incarnation);
                Ok(GenerationOutcome::Applied {
                    value,
                    incarnation,
                    generation: 0,
                })
            }
        }
    }

    /// The negative mutation plus its seed-clear upkeep, operating on an
    /// already-held `entries` write guard and an already-held `leased` read
    /// guard rather than acquiring its own -- so [`Self::learn`] can run this
    /// under the single critical section it holds, without a reentrant
    /// second acquisition of either lock on the same thread.
    fn observe_in(
        &self,
        entries: &mut BTreeMap<RegistryKey, LearnedEntry>,
        leased: &std::collections::HashSet<RegistryKey>,
        key: &RegistryKey,
        evidence: NegativeEvidence<'_>,
        now: Instant,
    ) -> ObserveOutcome {
        let outcome = self.observe_entry_in(entries, leased, key, evidence, now);
        if outcome == ObserveOutcome::Acting {
            self.lift_seed_clear(key);
        }
        outcome
    }

    /// [`Self::observe_in`]'s entry mutation, without the seed-clear upkeep.
    fn observe_entry_in(
        &self,
        entries: &mut BTreeMap<RegistryKey, LearnedEntry>,
        leased: &std::collections::HashSet<RegistryKey>,
        key: &RegistryKey,
        evidence: NegativeEvidence<'_>,
        now: Instant,
    ) -> ObserveOutcome {
        let NegativeEvidence {
            tier,
            phase,
            source,
            evidence_class,
        } = evidence;
        if let Some(existing) = entries.get_mut(key) {
            return match existing.verdict {
                // A negative with routing authority takes the whole entry from
                // a live advisory suspicion: phase, source, class, tier, timing
                // and counters move together, so nothing advisory is inherited.
                EntryVerdict::Negative
                    if negative_is_advisory(existing.phase, existing.source)
                        && !negative_is_advisory(phase, source) =>
                {
                    let (entry, outcome) =
                        self.fresh_entry(tier, phase, source, evidence_class, now);
                    *existing = entry;
                    outcome
                }
                // The reverse changes nothing: not even `last_seen`, which a
                // boundary restatement stamps its row with, so moving it would
                // renew the deadline at the next boot.
                EntryVerdict::Negative
                    if negative_is_advisory(phase, source)
                        && !negative_is_advisory(existing.phase, existing.source) =>
                {
                    ObserveOutcome::SuppressedByNegative
                }
                // Otherwise the evidence is of the resident negative's own
                // kind and runs the normal observe path: corroboration, or a
                // refresh that never weakens it.
                EntryVerdict::Negative => self.observe_existing(existing, tier, now),
                // Recency (settled rule): only a SELF-IDENTIFYING negative
                // supersedes a resident VerifiedWorking positive -- a directly
                // named failure is fresher, stronger evidence than the
                // structural positive, so it replaces and acts at once. An
                // INFERRED negative is sub-threshold evidence weaker than the
                // positive, so it is DROPPED and the verified entry stays
                // resident (the no-passive-clear philosophy: weak signal never
                // overturns strong). A later self-identifying negative still
                // replaces. The dropped inferred observation produces no acting
                // negative, hence `Pending`.
                EntryVerdict::Verified => match tier {
                    SignalTier::SelfIdentifying => {
                        let (entry, outcome) =
                            self.fresh_entry(tier, phase, source, evidence_class, now);
                        *existing = entry;
                        outcome
                    }
                    SignalTier::Inferred => ObserveOutcome::Pending,
                },
            };
        }
        if !self.make_room_for(entries, leased, key) {
            return ObserveOutcome::Refused;
        }
        let (entry, outcome) = self.fresh_entry(tier, phase, source, evidence_class, now);
        entries.insert(key.clone(), entry);
        outcome
    }

    /// Record one positive (VerifiedWorking) observation for
    /// `(state_key, feature_key)`. A structural positive acts on a single
    /// observation (self-identifying proof), never decays within a
    /// revision, never claims a re-probe slot, and never backs off.
    ///
    /// A no-op when a learned negative with routing authority resides for the
    /// key: a passive positive never clears an explicit or probe-confirmed
    /// negative -- the negative's decay / re-probe lifecycle owns clearing. A
    /// live advisory suspicion is replaced, because a replayed row is later
    /// than every row before it.
    ///
    /// Stage-two admission: pure over its arguments plus `now`, consulting
    /// only the resident registry state -- no internal clock.
    ///
    /// `PositiveOutcome::Refused`, with nothing stored, when the key is or
    /// normalizes into the envelope-field namespace; see [`Self::observe`].
    pub fn observe_positive(
        &self,
        state_key: &str,
        feature_key_raw: &str,
        provider_kind: &str,
        source: EvidenceSource,
        evidence_class: Option<&str>,
        now: Instant,
    ) -> PositiveOutcome {
        let target = LearnTarget::Screened(LearnKey {
            state_key,
            feature_key_raw,
            provider_kind,
        });
        let evidence = PositiveEvidence {
            source,
            evidence_class,
            order: PositiveOrder::Appended,
        };
        screened_positive(self.learn(LearnGate::Ungated, target, evidence, now))
    }

    /// [`Self::observe_positive`]'s mutation, operating on already-held
    /// guards; see [`Self::observe_in`].
    fn observe_positive_in(
        &self,
        entries: &mut BTreeMap<RegistryKey, LearnedEntry>,
        leased: &std::collections::HashSet<RegistryKey>,
        key: &RegistryKey,
        evidence: PositiveEvidence<'_>,
        now: Instant,
    ) -> PositiveOutcome {
        if let Some(existing) = entries.get_mut(key) {
            return match existing.verdict {
                // Direct evidence of the capability supersedes a live advisory
                // suspicion, but only when it is genuinely later: a completion
                // admitted before the suspicion landed does not clear it.
                EntryVerdict::Negative
                    if negative_is_advisory(existing.phase, existing.source)
                        && evidence.order.is_later_than(existing.incarnation) =>
                {
                    *existing = Self::fresh_positive(evidence.source, evidence.evidence_class, now);
                    PositiveOutcome::Recorded
                }
                EntryVerdict::Negative => PositiveOutcome::SuppressedByNegative,
                EntryVerdict::Verified => {
                    existing.observations = existing.observations.saturating_add(1);
                    existing.last_seen = now;
                    PositiveOutcome::Refreshed
                }
            };
        }
        if !self.make_room_for(entries, leased, key) {
            return PositiveOutcome::Refused;
        }
        entries.insert(
            key.clone(),
            Self::fresh_positive(evidence.source, evidence.evidence_class, now),
        );
        PositiveOutcome::Recorded
    }

    /// Dispatch-path query. Returns the routing decision for this target
    /// and feature, admitting exactly one re-probe when the decay window
    /// has lapsed.
    ///
    /// The generation-guarded dispatch path calls [`Self::acting_negative_for_in`]
    /// directly to avoid reacquiring `entries` under `guarded_keyed`; this
    /// ungated, self-locking form stays crate-visible for callers with no
    /// generation to validate against (see `UNGATED_REGISTRY_CALLS`).
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn acting_negative_for(
        &self,
        state_key: &str,
        feature_key_raw: &str,
        provider_kind: &str,
        now: Instant,
    ) -> RoutingDecision {
        let key = Self::make_key(state_key, feature_key_raw, provider_kind);

        // Fast path: a shared read lock covers the common non-expired case
        // and never blocks concurrent dispatch. Only a lapsed, unclaimed
        // negative needs the write lock below.
        {
            let entries = self.entries.read();
            match entries.get(&key) {
                None => return RoutingDecision::Allow,
                Some(entry) => {
                    if !entry.is_acting() {
                        return RoutingDecision::Allow;
                    }
                    let decision = entry.acting_decision();
                    // A Verified positive or an advisory F3+Live negative
                    // routes nothing and never claims a re-probe slot.
                    if matches!(decision, RoutingDecision::Allow) {
                        return RoutingDecision::Allow;
                    }
                    if !entry.has_lapsed(self.field_repair_table(), &key, now)
                        || entry.claim.is_some()
                    {
                        return decision;
                    }
                    // Lapsed and unclaimed: fall through to claim the probe.
                }
            }
        }

        // Slow path: claim the single re-probe slot, re-checking under the
        // exclusive lock (the entry may have changed since the read).
        let mut entries = self.entries.write();
        self.acting_negative_for_in(&mut entries, &key, now).0
    }

    /// [`Self::acting_negative_for`]'s claim-the-probe-slot logic, operating
    /// on an already-held `entries` write guard. A granted claim comes back
    /// with the id its settlement must present.
    ///
    /// [`Self::guarded_keyed`] holds `entries` for WRITE across every
    /// generation-validated call, including reads, so the fast read-only path
    /// above does not apply there: this is the body the generation-guarded
    /// read entry point runs directly.
    fn acting_negative_for_in(
        &self,
        entries: &mut BTreeMap<RegistryKey, LearnedEntry>,
        key: &RegistryKey,
        now: Instant,
    ) -> (RoutingDecision, Option<ProbeClaimId>) {
        match entries.get_mut(key) {
            None => (RoutingDecision::Allow, None),
            Some(entry) => {
                if !entry.is_acting() {
                    return (RoutingDecision::Allow, None);
                }
                let decision = entry.acting_decision();
                if matches!(decision, RoutingDecision::Allow) {
                    (RoutingDecision::Allow, None)
                } else if !entry.has_lapsed(self.field_repair_table(), key, now)
                    || entry.claim.is_some()
                {
                    (decision, None)
                } else {
                    let claim = self.mint_probe_claim();
                    entry.claim = Some(claim);
                    tracing::info!(
                        event = "expire_probe",
                        state_key = %routectl_core::sanitize_for_log(&key.state_key),
                        capability_key = %key.feature_key,
                        signal_tier = entry.signal.as_str(),
                        "lapsed learned negative admitted for its single re-probe",
                    );
                    (RoutingDecision::ProbeAdmitted, Some(claim))
                }
            }
        }
    }

    /// A claim id no earlier grant on this registry carried. Called only with
    /// `entries` held for writing, which orders every grant.
    fn mint_probe_claim(&self) -> ProbeClaimId {
        let previous = self
            .last_probe_claim
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        ProbeClaimId(previous.wrapping_add(1))
    }

    /// The claim holding the entry's re-probe slot, if any.
    #[cfg(test)]
    pub(crate) fn held_claim_for_tests(
        &self,
        state_key: &str,
        feature_key_raw: &str,
        provider_kind: &str,
    ) -> Option<ProbeClaimId> {
        let key = Self::make_key(state_key, feature_key_raw, provider_kind);
        self.entries.read().get(&key).and_then(|entry| entry.claim)
    }

    /// Read the resident negative's decay state WITHOUT claiming the
    /// re-probe slot. For callers that own their own admission discipline;
    /// the ordinary dispatch path uses [`Self::acting_negative_for`], which
    /// both reads and claims.
    ///
    /// The generation-guarded read path calls [`Self::negative_state_in`]
    /// directly to avoid reacquiring `entries` under `guarded_keyed`; this
    /// ungated, self-locking form stays crate-visible for callers with no
    /// generation to validate against (see `UNGATED_REGISTRY_CALLS`).
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn negative_state(
        &self,
        state_key: &str,
        feature_key_raw: &str,
        provider_kind: &str,
        now: Instant,
    ) -> NegativeState {
        let key = Self::make_key(state_key, feature_key_raw, provider_kind);
        let entries = self.entries.read();
        Self::negative_state_in(self.field_repair_table(), &entries, &key, now)
    }

    /// [`Self::negative_state`]'s body, reading from an already-held guard.
    fn negative_state_in(
        table: crate::router::FieldRepairTable,
        entries: &BTreeMap<RegistryKey, LearnedEntry>,
        key: &RegistryKey,
        now: Instant,
    ) -> NegativeState {
        let Some(entry) = entries.get(key) else {
            return NegativeState::Absent;
        };
        if !matches!(entry.verdict, EntryVerdict::Negative) || !entry.is_acting() {
            return NegativeState::Absent;
        }
        if entry.has_lapsed(table, key, now) {
            NegativeState::Lapsed
        } else {
            NegativeState::Acting
        }
    }

    /// Whether a resident acting VerifiedWorking positive owns this key.
    /// A positive never decays, so `now` is unused; it is kept for query-surface symmetry with the
    /// rest of the registry.
    pub fn is_verified_working(
        &self,
        state_key: &str,
        feature_key_raw: &str,
        provider_kind: &str,
        _now: Instant,
    ) -> bool {
        let key = Self::make_key(state_key, feature_key_raw, provider_kind);
        Self::is_verified_working_in(&self.entries.read(), &key)
    }

    /// [`Self::is_verified_working`]'s body, reading from an already-held guard.
    fn is_verified_working_in(
        entries: &BTreeMap<RegistryKey, LearnedEntry>,
        key: &RegistryKey,
    ) -> bool {
        entries.get(key).is_some_and(|entry| {
            matches!(entry.verdict, EntryVerdict::Verified) && entry.is_acting()
        })
    }

    /// Settle an in-flight re-probe with its outcome.
    pub fn record_probe_outcome(
        &self,
        state_key: &str,
        feature_key_raw: &str,
        provider_kind: &str,
        outcome: ProbeOutcome,
        now: Instant,
    ) {
        let key = Self::make_key(state_key, feature_key_raw, provider_kind);
        let mut entries = self.entries.write();
        self.record_probe_outcome_in(&mut entries, &key, outcome, ClaimRelease::Any, now);
    }

    /// [`Self::record_probe_outcome`]'s body, operating on an already-held
    /// `entries` write guard. A success clears the entry whoever holds its
    /// slot; the other outcomes act only when `release` names the claim holding
    /// it. Returns `false` only for a refusal that changed nothing: its entry is
    /// gone, or another claim or none holds the slot.
    fn record_probe_outcome_in(
        &self,
        entries: &mut BTreeMap<RegistryKey, LearnedEntry>,
        key: &RegistryKey,
        outcome: ProbeOutcome,
        release: ClaimRelease,
        now: Instant,
    ) -> bool {
        match outcome {
            ProbeOutcome::Success => {
                // Marked whether or not an entry was resident: the settlement
                // writes its `cleared` row either way, and replay marks from it.
                self.mark_seed_cleared(key);
                if let Some(entry) = entries.remove(key) {
                    tracing::info!(
                        event = "clear",
                        state_key = %routectl_core::sanitize_for_log(&key.state_key),
                        capability_key = %key.feature_key,
                        signal_tier = entry.signal.as_str(),
                        "learned-capability negative cleared by successful re-probe",
                    );
                }
                true
            }
            ProbeOutcome::SameCapabilityRejection => {
                let Some(entry) = entries.get_mut(key) else {
                    return false;
                };
                if !entry.is_held_under(release) {
                    return false;
                }
                entry.consecutive_failed_probes = entry.consecutive_failed_probes.saturating_add(1);
                entry.observations = entry.observations.saturating_add(1);
                entry.last_seen = now;
                entry.release_claim(release);
                let window = self.backoff_window(key, entry.consecutive_failed_probes);
                entry.expires_at = now + window;
                true
            }
            ProbeOutcome::OtherError => {
                if let Some(entry) = entries.get_mut(key) {
                    entry.release_claim(release);
                }
                true
            }
        }
    }

    /// Snapshot every resident entry in the fixed contract shape.
    pub fn snapshot(&self) -> Vec<LearnedRegistryEntry> {
        self.note_snapshot_read();
        self.entries
            .read()
            .iter()
            .map(|(key, entry)| Self::snapshot_row(self.field_repair_table(), key, entry))
            .collect()
    }

    /// Snapshot, in the fixed contract shape, only the versions a reader would
    /// act on: each entry recorded under the kind `current_kind` resolves for
    /// its lane.
    ///
    /// The version selection every display surface reads, through
    /// [`Self::owned_recorded_snapshot`]. The registry can hold one version
    /// per kind for a `(lane, capability)`, and only the current kind's acts,
    /// so a surface reading [`Self::snapshot`] would report a verdict no
    /// dispatch acts on and could list the same cell twice.
    ///
    /// A row recorded under the empty kind is never returned: the empty kind
    /// is what an unconfigured lane resolves to, so a reader with no kind
    /// sees nothing rather than a kindless version.
    pub fn owned_snapshot<'k>(
        &self,
        current_kind: impl Fn(&str) -> &'k str,
    ) -> Vec<LearnedRegistryEntry> {
        self.owned_recorded_snapshot(current_kind)
            .into_iter()
            .map(|recorded| recorded.entry)
            .collect()
    }

    /// [`Self::owned_snapshot`], each row read together with the kind and
    /// incarnation it was captured at, so a value can be resolved for exactly
    /// that lifecycle.
    pub fn owned_recorded_snapshot<'k>(
        &self,
        current_kind: impl Fn(&str) -> &'k str,
    ) -> Vec<RecordedLearnedEntry> {
        self.note_snapshot_read();
        self.shared_entries()
            .iter()
            .filter(|(key, _)| key.is_owned_under(&current_kind))
            .map(|(key, entry)| Self::recorded_row(self.field_repair_table(), key, entry))
            .collect()
    }

    /// The rows of [`Self::owned_recorded_snapshot`], each with whether it acts
    /// and whether its re-probe is claimed, all from one shared acquisition.
    ///
    /// `clock` runs once, under the guards, and its answer is returned: with
    /// `Instant::now` every row's `first_seen` and `last_seen` lie at or before
    /// it.
    pub(crate) fn owned_snapshot_with_standing<'k>(
        &self,
        clock: impl FnOnce() -> Instant,
        current_kind: impl Fn(&str) -> &'k str,
    ) -> (Vec<StandingRow>, Instant) {
        self.note_snapshot_read();
        let table = self.field_repair_table();
        let entries = self.shared_entries();
        let leases = self.shared_leases();
        let now = clock();
        let rows = entries
            .iter()
            .filter(|(key, _)| key.is_owned_under(&current_kind))
            .map(|(key, entry)| StandingRow {
                recorded: Self::recorded_row(table, key, entry),
                acts: Self::field_verdict_acts_in(table, &entries, &leases, key, now),
                is_claimed: entry.claim.is_some(),
            })
            .collect();
        (rows, now)
    }

    /// Snapshot every resident entry together with the provider kind it was
    /// written under.
    pub fn recorded_snapshot(&self) -> Vec<RecordedLearnedEntry> {
        self.entries
            .read()
            .iter()
            .map(|(key, entry)| Self::recorded_row(self.field_repair_table(), key, entry))
            .collect()
    }

    /// The entries under a SHARED guard, reported to the acquire hook as
    /// `entries.shared` so a test can tell it from an exclusive acquisition.
    fn shared_entries(&self) -> RwLockReadGuard<'_, BTreeMap<RegistryKey, LearnedEntry>> {
        let entries = self.entries.read();
        self.note_acquired("entries.shared");
        entries
    }

    /// The purge leases under a shared guard, reported as
    /// `purge_leases.shared`. Taken after [`Self::shared_entries`].
    fn shared_leases(&self) -> RwLockReadGuard<'_, std::collections::HashSet<RegistryKey>> {
        let leases = self.purge_leases.read();
        self.note_acquired("purge_leases.shared");
        leases
    }

    /// Whether `key` is a field verdict dispatch would act on at `now`, on
    /// already-held guards.
    fn field_verdict_acts_in(
        table: crate::router::FieldRepairTable,
        entries: &BTreeMap<RegistryKey, LearnedEntry>,
        leases: &std::collections::HashSet<RegistryKey>,
        key: &RegistryKey,
        now: Instant,
    ) -> bool {
        crate::field_capability::capability_key_is_field_verdict(&key.feature_key)
            // A key a purge has captured is refused, exactly as the per-key
            // primitive refuses it: acting on one would act on state the purge
            // already owns.
            && !leases.contains(key)
            // The SAME acting predicate the per-key read applies, over the same
            // map -- not a second spelling of it. A copy here could disagree
            // about a lapsed or non-negative entry, and the status surface would
            // then report a verdict acting that no dispatch would act on.
            && matches!(
                Self::negative_state_in(table, entries, key, now),
                NegativeState::Acting
            )
    }

    fn snapshot_row(
        table: crate::router::FieldRepairTable,
        key: &RegistryKey,
        entry: &LearnedEntry,
    ) -> LearnedRegistryEntry {
        LearnedRegistryEntry {
            state_key: key.state_key.clone(),
            feature_key: key.feature_key.clone(),
            verdict: entry.read_verdict(),
            signal_tier: entry.signal,
            observations: entry.observations,
            first_seen: entry.first_seen,
            last_seen: entry.last_seen,
            expires_at: entry.expires_at,
            evidence_class: entry.evidence_class.clone(),
            phase: entry.phase,
            source: entry.source,
            recheck_owned: key.recheck_owned(table),
            value: None,
        }
    }

    fn recorded_row(
        table: crate::router::FieldRepairTable,
        key: &RegistryKey,
        entry: &LearnedEntry,
    ) -> RecordedLearnedEntry {
        RecordedLearnedEntry {
            entry: Self::snapshot_row(table, key, entry),
            provider_kind: key.provider_kind.clone(),
            incarnation: entry.incarnation,
        }
    }

    /// Snapshot every resident field-namespace entry with the identity and
    /// incarnation a cold-rebuild canary seed needs.
    ///
    /// Narrow and crate-private by design: this is a read for exactly one
    /// caller (the cold-rebuild canary seed) and carries only what that
    /// caller needs, rather than widening the general-purpose
    /// [`LearnedRegistryEntry`] snapshot with a field this class alone
    /// uses. `capability_key` here is `RegistryKey::feature_key`, already
    /// normalized -- the same string a [`crate::field_verdict::FieldVerdictKey`]
    /// carries for the same identity.
    pub(crate) fn field_seed_snapshot(&self) -> Vec<FieldSeedEntry> {
        self.entries
            .read()
            .iter()
            .filter(|(key, _)| {
                crate::field_capability::capability_key_is_field_verdict(&key.feature_key)
            })
            .map(|(key, entry)| FieldSeedEntry {
                state_key: key.state_key.clone(),
                capability_key: key.feature_key.clone(),
                provider_kind: key.provider_kind.clone(),
                incarnation: entry.incarnation,
                observations: entry.observations,
                acting: matches!(entry.acting_decision(), RoutingDecision::RouteAway { .. }),
            })
            .collect()
    }

    /// Export every entry at full fidelity for hot-reload carry-over.
    pub fn export_entries(&self) -> Vec<ExportedEntry> {
        self.entries
            .read()
            .iter()
            .map(|(key, entry)| ExportedEntry {
                state_key: key.state_key.clone(),
                feature_key: key.feature_key.clone(),
                verdict: entry.verdict,
                signal: entry.signal,
                observations: entry.observations,
                first_seen: entry.first_seen,
                last_seen: entry.last_seen,
                expires_at: entry.expires_at,
                phase: entry.phase,
                source: entry.source,
                in_flight: entry.claim.is_some(),
                consecutive_failed_probes: entry.consecutive_failed_probes,
                evidence_class: entry.evidence_class.clone(),
                provider_kind: key.provider_kind.clone(),
            })
            .collect()
    }

    /// Bulk-load previously exported entries, honoring the global cap and the
    /// per-lane beta bound; an entry the beta bound refuses is dropped.
    ///
    /// Not screened against the envelope-field namespace: every caller is a
    /// test or test-utils seam planting arbitrary registry state, including
    /// `field:` negatives the field-verdict writer would have admitted. A
    /// production caller must screen each entry before importing it.
    pub fn import_entries(&self, entries: Vec<ExportedEntry>) {
        let mut map = self.entries.write();
        let leased = self.purge_leases.read();
        for exported in entries {
            // The exported feature key is already normalized (every insert
            // path runs `normalize_capability_key`, which is idempotent),
            // so the round-trip preserves the canonical key.
            let key = RegistryKey {
                state_key: exported.state_key,
                provider_kind: exported.provider_kind,
                feature_key: exported.feature_key,
            };
            if !map.contains_key(&key) && !self.make_room_for(&mut map, &leased, &key) {
                continue;
            }
            map.insert(
                key,
                LearnedEntry {
                    // A carried-over entry starts a fresh incarnation in the new
                    // registry: the value is process-local in-memory sequencing,
                    // never persisted, so importing one would compare against a
                    // sequence it did not come from.
                    incarnation: 0,
                    verdict: exported.verdict,
                    signal: exported.signal,
                    observations: exported.observations,
                    first_seen: exported.first_seen,
                    last_seen: exported.last_seen,
                    expires_at: exported.expires_at,
                    phase: exported.phase,
                    source: exported.source,
                    // A probe settling on the pre-swap router cannot clear a
                    // slot copied onto the new one, so carry across as free.
                    claim: None,
                    consecutive_failed_probes: exported.consecutive_failed_probes,
                    evidence_class: exported.evidence_class,
                },
            );
        }
    }

    /// Drop every entry.
    #[cfg(test)]
    pub fn clear_all(&self) {
        self.entries.write().clear();
    }

    /// Lapse the entry keyed by `(state_key, feature_key)` into a single
    /// re-probe: set its `expires_at` to `now` so the next dispatch admits
    /// a probe, WITHOUT touching observation count, signal tier, or backoff
    /// history. Also releases any in-flight slot so the lapse takes effect
    /// immediately. A no-op when no such entry is resident. Returns whether
    /// an entry was expired.
    ///
    /// The targeted counterpart to `clear_all`: used on a
    /// hot-reload when the operator override cell governing this key changed,
    /// so the resident verdict is re-verified against live upstream behavior
    /// rather than either trusted blindly or dropped along with every
    /// unrelated negative.
    pub fn expire_keyed(
        &self,
        state_key: &str,
        feature_key_raw: &str,
        provider_kind: &str,
        now: Instant,
    ) -> bool {
        let key = Self::make_key(state_key, feature_key_raw, provider_kind);
        let mut entries = self.entries.write();
        Self::expire_keyed_in(&mut entries, &key, now)
    }

    /// [`Self::expire_keyed`]'s body, operating on an already-held `entries`
    /// write guard.
    fn expire_keyed_in(
        entries: &mut BTreeMap<RegistryKey, LearnedEntry>,
        key: &RegistryKey,
        now: Instant,
    ) -> bool {
        match entries.get_mut(key) {
            Some(entry) => {
                entry.expires_at = now;
                entry.claim = None;
                true
            }
            None => false,
        }
    }

    /// Whether the registry holds no entries.
    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.entries.read().is_empty()
    }

    /// Remove the resident entry keyed by `(state_key, feature_key)`
    /// outright, returning whether one was present. The keyed counterpart
    /// to the `record_probe_outcome(Success)` clear, without its seed-clear
    /// marker (a warm rebuild replays a persisted `cleared` row through
    /// [`Self::replay_cleared`], which also records the marker). Unlike
    /// `expire_keyed`, this drops the entry entirely rather than lapsing it
    /// into a single re-probe -- the settlement already proved the target
    /// works, so there is nothing to re-verify.
    pub fn remove_keyed(
        &self,
        state_key: &str,
        feature_key_raw: &str,
        provider_kind: &str,
    ) -> bool {
        let key = Self::make_key(state_key, feature_key_raw, provider_kind);
        Self::remove_keyed_in(&mut self.entries.write(), &key)
    }

    /// [`Self::remove_keyed`] for a field verdict, keyed by its minted identity.
    pub(crate) fn remove_field_verdict(&self, key: &FieldVerdictKey) -> bool {
        self.remove_keyed(
            key.registry_key(),
            key.capability_key(),
            key.provider_kind(),
        )
    }

    /// [`Self::remove_keyed`]'s body, operating on an already-held `entries`
    /// write guard.
    fn remove_keyed_in(
        entries: &mut BTreeMap<RegistryKey, LearnedEntry>,
        key: &RegistryKey,
    ) -> bool {
        entries.remove(key).is_some()
    }

    /// Replay a persisted `cleared` row: remove the resident entry, and record
    /// the seed-clear marker when the installed seed covers the key, whether or
    /// not an entry was resident. Returns whether an entry was removed.
    pub fn replay_cleared(
        &self,
        state_key: &str,
        feature_key_raw: &str,
        provider_kind: &str,
    ) -> bool {
        let key = Self::make_key(state_key, feature_key_raw, provider_kind);
        let mut entries = self.entries.write();
        self.mark_seed_cleared(&key);
        Self::remove_keyed_in(&mut entries, &key)
    }

    /// Replay a re-probe the upstream refused again at `now`: back the resident
    /// negative off from there, as the live settlement did. Returns `false`,
    /// changing nothing, when no acting negative with routing authority is
    /// resident.
    ///
    /// Rows are appended when their request ends, so a refusal that followed
    /// this one can be replayed before it. Unless `now` is later than the
    /// entry's last refusal, only the observation is counted: the later refusal
    /// already set the deadline, and backing off from it would restrict for
    /// longer than the live process did.
    pub(crate) fn replay_refused_recheck(&self, key: LearnKey<'_>, now: Instant) -> bool {
        let key = key.registry_key();
        let mut entries = self.entries.write();
        let Some(entry) = entries
            .get_mut(&key)
            .filter(|entry| entry.restricts_routing())
        else {
            return false;
        };
        if now <= entry.last_seen {
            entry.observations = entry.observations.saturating_add(1);
            return true;
        }
        self.record_probe_outcome_in(
            &mut entries,
            &key,
            ProbeOutcome::SameCapabilityRejection,
            ClaimRelease::Any,
            now,
        );
        true
    }

    /// Move entries replayed on a clock `lead` ahead of this process's onto its
    /// own. For a registry that holds replayed entries only.
    ///
    /// A time before the clock's first instant becomes that instant, which an
    /// acting negative's deadline reads as lapsed. Two negatives with such a
    /// deadline are dropped instead: one the free re-check owns, whose
    /// [`RECHECK_BACKSTOP`] would start over, and a pending inferred one, whose
    /// corroboration window would.
    pub(crate) fn settle_replayed_times(&self, lead: Duration) {
        if lead.is_zero() {
            return;
        }
        let first = first_instant();
        let settled = |at: Instant| at.checked_sub(lead);
        let table = self.field_repair_table();
        self.entries.write().retain(|key, entry| {
            let expires_at = settled(entry.expires_at);
            entry.first_seen = settled(entry.first_seen).unwrap_or(first);
            entry.last_seen = settled(entry.last_seen).unwrap_or(first);
            entry.expires_at = expires_at.unwrap_or(first);
            expires_at.is_some()
                || matches!(entry.verdict, EntryVerdict::Verified)
                || (entry.is_acting() && !key.recheck_owned(table))
        });
    }

    /// Whether the shipped seed is cleared for `(state_key, feature_key)` under
    /// `provider_kind`. Only a beta key can carry a marker.
    pub fn seed_cleared(
        &self,
        state_key: &str,
        feature_key_raw: &str,
        provider_kind: &str,
    ) -> bool {
        let key = Self::make_key(state_key, feature_key_raw, provider_kind);
        self.seed_clears.read().contains(&key)
    }

    /// Every cleared seed cell, in key order. A read-only view for display.
    pub fn seed_clear_snapshot(&self) -> Vec<SeedClearMarker> {
        self.seed_clears
            .read()
            .iter()
            .map(|key| SeedClearMarker {
                state_key: key.state_key.clone(),
                provider_kind: key.provider_kind.clone(),
                feature_key: key.feature_key.clone(),
            })
            .collect()
    }

    /// The closed field-repair table this registry and every Router attached to
    /// it read: the installed one, or the build's default. The first read
    /// fixes the table, so nothing installed later can change the rows a
    /// verdict was already decided against.
    pub(crate) fn field_repair_table(&self) -> crate::router::FieldRepairTable {
        *self
            .field_repair_table
            .get_or_init(crate::router::FieldRepairTable::default)
    }

    /// Install `table` as this registry's closed field-repair table. Fails,
    /// handing `table` back, once a table is fixed: by an earlier install or by
    /// any read.
    #[cfg(any(test, feature = "test-utils"))]
    pub(crate) fn set_field_repair_table(
        &self,
        table: crate::router::FieldRepairTable,
    ) -> Result<(), crate::router::FieldRepairTable> {
        self.field_repair_table.set(table)
    }

    /// An empty registry to replay a rebuild into before it is committed to
    /// this one: same tuning, seed scope and field-repair table, no entries.
    pub fn empty_rebuild_scratch(&self) -> Self {
        let scratch = Self {
            field_repair_table: std::sync::OnceLock::from(self.field_repair_table()),
            ..Self::new(self.decay(), self.inferred_window(), self.max_entries())
        };
        scratch.set_seed_scope(self.seed_scope());
        scratch
    }

    /// Install the seed whose cells may carry a marker. Markers already
    /// recorded are left alone; the scope bounds only new ones.
    pub fn set_seed_scope(&self, scope: BetaSeedScope) {
        *self.seed_scope.write() = scope;
    }

    /// The installed seed scope.
    pub fn seed_scope(&self) -> BetaSeedScope {
        *self.seed_scope.read()
    }

    /// Drop the marker recorded under `recorded_kind` for
    /// `(state_key, feature_key)`, returning whether one was present. For the
    /// owner sweep, which decides from [`Self::seed_clear_snapshot`].
    pub(crate) fn remove_seed_clear(
        &self,
        state_key: &str,
        feature_key: &str,
        recorded_kind: &str,
    ) -> bool {
        let key = Self::make_key(state_key, feature_key, recorded_kind);
        self.seed_clears.write().remove(&key)
    }

    /// Record the seed-clear marker for `key` when the installed seed covers
    /// its cell: a marker anywhere else changes no withholding decision.
    fn mark_seed_cleared(&self, key: &RegistryKey) {
        if self
            .seed_scope()
            .covers(&key.provider_kind, &key.feature_key)
        {
            self.seed_clears.write().insert(key.clone());
        }
    }

    /// Drop `key`'s seed-clear marker: an acting learned negative now speaks for
    /// the cell, so if that negative later leaves (evicted, or purged without a
    /// durable clear) the seed withholds again rather than a stale lift sending.
    /// A positive keeps the marker: it sends anyway, and losing it to the lane
    /// cap must not re-seed a flag both the operator and the upstream accepted.
    fn lift_seed_clear(&self, key: &RegistryKey) {
        if capability_key_is_beta(&key.feature_key) {
            self.seed_clears.write().remove(key);
        }
    }

    /// The ACTIVE router generation.
    ///
    /// One registry instance is shared across Router generations (a reload
    /// attaches the replacement Router to the SAME `Arc` rather than copying
    /// entries into a fresh one), so an in-flight request can submit an
    /// operation from a Router that has since been replaced. This counter is
    /// how such an operation is recognized: a Router carries the generation it
    /// was published at, and the `*_in_generation` entry points compare it
    /// against this value.
    pub fn generation(&self) -> u64 {
        *self.generation.read()
    }

    /// Advance to the next generation and return it.
    ///
    /// Called once per successful boundary, AFTER the tombstone batch is
    /// durable and BEFORE the replacement Router is published, so there is no
    /// window in which the new generation is active but its boundary is not
    /// recorded.
    #[cfg(test)]
    pub(crate) fn advance_generation(&self) -> u64 {
        let mut generation = self.generation.write();
        *generation = generation.saturating_add(1);
        *generation
    }

    /// The current decay window.
    pub fn decay(&self) -> Duration {
        self.tuning.read().decay
    }

    /// The current inferred-corroboration window.
    pub fn inferred_window(&self) -> Duration {
        self.tuning.read().inferred_window
    }

    /// The current resident-entry cap.
    pub fn max_entries(&self) -> usize {
        self.tuning.read().max_entries
    }

    /// Apply hot-reloaded `[capability]` tempo and capacity in place.
    ///
    /// Resident entries keep the `expires_at` they were stamped with; the new
    /// decay governs subsequent observations. Re-stamping live entries would
    /// let a reload extend or truncate verdicts that were already acting,
    /// which is a routing change the operator did not ask for.
    pub fn retune(&self, decay: Duration, inferred_window: Duration, max_entries: usize) {
        *self.tuning.write() = RegistryTuning {
            decay,
            inferred_window,
            max_entries,
        };
    }

    /// Run `op` under the generation guard.
    ///
    /// THE single validated-operation shape. The generation READ lock is
    /// acquired first and held across `op`, so the effective generation an
    /// operation is stamped with and the entries work it describes are one
    /// atomic step: a boundary transition (which takes the same lock for
    /// WRITING, in the same order) cannot land between them.
    ///
    /// Every key is admissible from any generation: its truth does not depend
    /// on the catalog revision, so an older generation observing one is still
    /// observing a fact.
    /// The per-key guarded operation: [`Self::guarded_keyed`] with the key built
    /// from the same three components the operation itself keys on, so the lease
    /// validated is the lease for the entry being mutated.
    ///
    /// EVERY per-key generation-validated path goes through this rather than
    /// through `guarded`, which is what makes lease-awareness structural: a path
    /// that forgets would have to pass `None` explicitly, and the only callers
    /// entitled to do that are the whole-registry ones.
    fn guarded_for<T>(
        &self,
        generation: u64,
        state_key: &str,
        feature_key_raw: &str,
        provider_kind: &str,
        op: impl FnOnce(
            &mut BTreeMap<RegistryKey, LearnedEntry>,
            &std::collections::HashSet<RegistryKey>,
        ) -> T,
    ) -> GenerationOutcome<T> {
        let key = Self::make_key(state_key, feature_key_raw, provider_kind);
        self.guarded_keyed(generation, Some(&key), Intent::Mutate, feature_key_raw, op)
    }

    /// [`Self::guarded_for`] for a READ: same validation and same lease refusal,
    /// but it consumes no incarnation.
    ///
    /// An incarnation names a VERSION of a key's state, and a read produces none.
    /// Minting one would advance the sequence for nothing -- and on a read-heavy
    /// daemon it would burn ordering space that only mutations should consume,
    /// eventually exhausting a sequence no mutation had used.
    fn guarded_read<T>(
        &self,
        generation: u64,
        state_key: &str,
        feature_key_raw: &str,
        provider_kind: &str,
        op: impl FnOnce(
            &mut BTreeMap<RegistryKey, LearnedEntry>,
            &std::collections::HashSet<RegistryKey>,
        ) -> T,
    ) -> GenerationOutcome<T> {
        let key = Self::make_key(state_key, feature_key_raw, provider_kind);
        self.guarded_keyed(generation, Some(&key), Intent::Read, feature_key_raw, op)
    }

    /// [`Self::guarded`] with the full registry key, so the purge lease can be
    /// validated in the SAME acquisition as the generation.
    ///
    /// The lease check lives HERE rather than at each call site, and that is the
    /// point: a check-then-lock at the caller (the shape this replaces) leaves a
    /// window where a lease is taken between the check and the mutation, so the
    /// mutation refreshes an entry a purge has already captured. Folding it in
    /// means every path reaching this primitive is lease-aware by construction,
    /// and a new path cannot forget.
    ///
    /// `key` is `None` only for the whole-registry operations that name no single
    /// key (there is nothing for a per-key lease to say about them).
    ///
    /// Locks in the documented order, once, top to bottom:
    /// `generation -> pending_generation -> entries -> purge_leases`.
    ///
    /// `entries` is taken for WRITE unconditionally, for both `Intent::Mutate`
    /// and `Intent::Read`: [`Self::prepare_purge`] takes `entries` then
    /// `purge_leases` in that same order, so a read-then-maybe-write shape
    /// here (matching the entries lock mode to the intent) would reopen
    /// exactly the AB/BA hazard this ordering exists to close -- a purge
    /// reservation contending with a generation-guarded READ (reachable on
    /// the live dispatch path via `beta_reading_in_generation`) just as
    /// readily as with a mutation. `op` is handed the write guard's `&mut`
    /// map directly, plus the already-held lease set, so nothing it calls
    /// needs -- or is tempted -- to re-acquire either lock on this thread.
    fn guarded_keyed<T>(
        &self,
        generation: u64,
        key: Option<&RegistryKey>,
        intent: Intent,
        feature_key: &str,
        op: impl FnOnce(
            &mut BTreeMap<RegistryKey, LearnedEntry>,
            &std::collections::HashSet<RegistryKey>,
        ) -> T,
    ) -> GenerationOutcome<T> {
        self.guarded_keyed_checked(generation, None, key, intent, feature_key, op)
            .unwrap_or(GenerationOutcome::Stale)
    }

    /// [`Self::guarded_keyed`] that also refuses with [`LearningClosed`] when
    /// `lifetime` is given and is no longer the registry's current learning
    /// lifetime. The check runs under the held `generation` read lock, which
    /// [`Self::close_learning_lifetime`] needs for writing, so it is atomic
    /// with the operation.
    fn guarded_keyed_checked<T>(
        &self,
        _generation: u64,
        lifetime: Option<u64>,
        key: Option<&RegistryKey>,
        intent: Intent,
        _feature_key: &str,
        op: impl FnOnce(
            &mut BTreeMap<RegistryKey, LearnedEntry>,
            &std::collections::HashSet<RegistryKey>,
        ) -> T,
    ) -> Result<GenerationOutcome<T>, LearningClosed> {
        // ONE critical section. Every guard taken here is HELD across `op`, in
        // the documented order, and released together at the end -- so
        // validation, the lease check, the incarnation reservation and the
        // mutation are indivisible.
        let active = self.generation.read();
        self.note_acquired("generation");
        if let Some(lifetime) = lifetime {
            let current = *self.learning_lifetime.read();
            self.note_acquired("learning_lifetime");
            if lifetime != current {
                return Err(LearningClosed);
            }
        }
        let pending = self.pending_generation.read();
        self.note_acquired("pending_generation");
        // `entries` before `purge_leases`, the documented order, held across
        // `op` below -- so `prepare_purge` (which takes the same two locks in
        // the same order) cannot interleave at all while this runs.
        let mut entries = self.entries.write();
        self.note_acquired("entries");
        let leases = self.purge_leases.read();
        self.note_acquired("purge_leases");
        if let Some(key) = key
            && leases.contains(key)
        {
            return Ok(GenerationOutcome::Reserved);
        }
        // Fired with EVERY guard held, immediately before the operation, to prove
        // they are one critical section: a competing boundary or purge needs a
        // write lock on state held here, so it cannot interleave.
        #[cfg(test)]
        if let Some(hook) = self.pause_hook.lock().as_ref() {
            hook();
        }
        // RESERVED BEFORE the mutation, so exhaustion mutates nothing. The
        // previous shape allocated afterwards and turned exhaustion into a
        // refusal for a mutation that had already happened -- the entry moved
        // while the caller was told nothing did, and no event described it.
        //
        // A read or no-op operation allocates nothing (`key` is `None`, or the
        // caller asks for no stamp): an incarnation names a VERSION of a key's
        // state, so minting one for an operation that produced no new version
        // would advance the sequence without anything to describe.
        let is_new_version = key.is_some_and(|key| match intent {
            Intent::Mutate => true,
            Intent::MutateHeld(claim) => entries
                .get(key)
                .is_none_or(|entry| entry.is_held_under(ClaimRelease::Held(claim))),
            Intent::Read => false,
        });
        let reserved = if is_new_version {
            match self.reserve_incarnation() {
                Some(reserved) => Some(reserved),
                None => return Ok(GenerationOutcome::Exhausted),
            }
        } else {
            // A read, a refusal that lost its hold, or a whole-registry operation
            // naming no key: no version is produced, so none is named.
            None
        };
        // Reports the generation active AT operation time; still under the
        // guard, so it equals what was validated.
        #[cfg(test)]
        if let Some(probe) = self.probe_hook.lock().as_ref() {
            probe(*active);
        }
        let out = op(&mut entries, &leases);
        // Stamped from the value reserved above, so the entry carries exactly the
        // incarnation this call was promised. Applied directly on the guard
        // already held here, rather than through a standalone method that
        // would have to re-lock `entries` on the same thread.
        let incarnation = match (key, reserved) {
            (Some(key), Some(reserved)) => {
                if let Some(entry) = entries.get_mut(key) {
                    entry.incarnation = reserved;
                }
                reserved
            }
            // A read: reports the resident entry's own incarnation, or zero when
            // the key holds nothing.
            _ => key.map_or(0, |key| entries.get(key).map_or(0, |e| e.incarnation)),
        };
        // The effective generation, chosen while the guard still holds: pending
        // when a boundary is admitted-but-uncommitted, otherwise active.
        let generation = pending.map_or(*active, |r| r.generation);
        drop(leases);
        drop(entries);
        drop(pending);
        drop(active);
        Ok(GenerationOutcome::Applied {
            value: out,
            incarnation,
            generation,
        })
    }

    /// Reserve the next incarnation WITHOUT touching any entry.
    ///
    /// `None` on exhaustion, which the caller turns into a distinct refusal
    /// before it mutates anything. Checked rather than wrapping: a wrapped value
    /// would let a superseded event compare as newer than the purge that
    /// superseded it.
    fn reserve_incarnation(&self) -> Option<u64> {
        let mut next = self.next_incarnation.write();
        let Some(allocated) = next.checked_add(1) else {
            drop(next);
            self.exhausted_incarnations
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            tracing::error!(
                event = "incarnation_exhausted",
                "the learned-capability incarnation sequence is exhausted; refusing the \
                 mutation rather than wrapping, since a wrapped value would order a superseded \
                 event as newer than the purge that superseded it",
            );
            return None;
        };
        *next = allocated;
        Some(allocated)
    }

    /// The resident entry's incarnation, or zero when the key holds nothing.
    /// Test-only direct query; production reads the incarnation off the
    /// `GenerationOutcome` [`Self::guarded_keyed`] returns.
    ///
    /// Gate widened alongside its one caller `resident_incarnation_for_tests`; see
    /// that method for why. Absent from every release build either way.
    #[cfg(any(test, feature = "test-utils"))]
    fn resident_incarnation(&self, key: &RegistryKey) -> u64 {
        self.entries.read().get(key).map_or(0, |e| e.incarnation)
    }

    /// Install a test hook fired between generation validation and the guarded
    /// operation. Test-only; see [`Self::guarded`].
    #[cfg(test)]
    pub(crate) fn set_generation_pause_hook(&self, hook: Box<dyn Fn() + Send + Sync>) {
        *self.pause_hook.lock() = Some(hook);
    }

    /// Force the active generation, for tests that must reach a boundary value
    /// (`u64::MAX`) that no realistic number of reloads would produce.
    #[cfg(test)]
    pub(crate) fn set_generation_for_test(&self, generation: u64) {
        let mut slot = self.generation.write();
        *slot = generation;
    }

    /// Install a test hook fired immediately after each named lock is acquired.
    /// Test-only; see the `acquire_hook` field.
    ///
    /// The callback must not touch this registry: it runs with at least one guard
    /// held, so re-entering would self-deadlock. Signalling a channel or barrier
    /// is the intended use.
    #[cfg(test)]
    pub(crate) fn set_lock_acquire_hook(&self, hook: Box<dyn Fn(&'static str) + Send + Sync>) {
        *self.acquire_hook.lock() = Some(hook);
    }

    /// Fire the acquisition hook for `lock`, if one is installed.
    #[cfg(test)]
    fn note_acquired(&self, lock: &'static str) {
        // Cloned out from under its own lock first: holding the hook slot while
        // the callback runs would deadlock a callback that installs another hook.
        let hook = self.acquire_hook.lock();
        if let Some(hook) = hook.as_ref() {
            hook(lock);
        }
    }

    /// No-op when not testing.
    #[cfg(not(test))]
    #[inline]
    #[allow(clippy::unused_self, clippy::needless_pass_by_value)]
    const fn note_acquired(&self, _lock: &'static str) {}

    /// Count one [`Self::snapshot`] call and, while instrumented, PERTURB what the
    /// next one returns.
    ///
    /// Two effects from one hook deliberately. The count makes "one read" assertable
    /// directly. The perturbation is what makes it assertable for the right reason:
    /// a test that only counted would still pass if a second read happened to
    /// return the same entries, which it usually would -- so under instrumentation
    /// each successive read is made to answer DIFFERENTLY, and a consumer that read
    /// twice then assembles two lists that cannot be reconciled. That turns a
    /// coherence claim from "the source looks like it reads once" into a behavior.
    ///
    /// Gated to test/`test-utils` builds and inert unless a test installs the
    /// instrument, so production takes one atomic increment and nothing else.
    #[cfg(any(test, feature = "test-utils"))]
    fn note_snapshot_read(&self) {
        self.snapshot_reads
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    /// No-op when not testing.
    #[cfg(not(any(test, feature = "test-utils")))]
    #[inline]
    #[allow(clippy::unused_self)]
    const fn note_snapshot_read(&self) {}

    /// How many snapshot reads this registry has served: [`Self::snapshot`],
    /// [`Self::owned_recorded_snapshot`] (which [`Self::owned_snapshot`] calls)
    /// and the paired read behind `Router::answered_capability_snapshot`.
    ///
    /// The executable half of the one-read contract: a consumer claiming to derive
    /// two lists from one snapshot is checked against this, not against its source
    /// text.
    #[cfg(any(test, feature = "test-utils"))]
    #[doc(hidden)]
    pub fn snapshot_reads(&self) -> usize {
        self.snapshot_reads
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Make the NEXT snapshot read answer differently from this one, by planting an
    /// extra resident entry per read.
    ///
    /// The perturbation a count alone cannot provide. Installed by a test, then any
    /// consumer that reads twice sees two different registries and its own
    /// consistency assertions fail -- which is the behavior, rather than an
    /// inference from how the code is written.
    #[cfg(any(test, feature = "test-utils"))]
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn perturb_each_snapshot_read_for_tests(&self, entry: ExportedEntry) {
        let reads = self.snapshot_reads();
        let mut planted = entry;
        // A key unique per read, so read N and read N+1 differ.
        planted.feature_key = format!("{}#perturbed{reads}", planted.feature_key);
        self.import_entries(vec![planted]);
    }

    /// Install a test hook fired from inside the guarded operation with the
    /// generation active at that moment. Test-only; see [`Self::guarded`].
    #[cfg(test)]
    pub(crate) fn set_generation_probe_hook(&self, hook: Box<dyn Fn(u64) + Send + Sync>) {
        *self.probe_hook.lock() = Some(hook);
    }

    /// Install a one-shot test hook fired by
    /// `observe_in_generation_with_observations` itself, after its own guard
    /// releases and before it returns. Test-only; see the
    /// `post_observe_hook` field.
    #[cfg(test)]
    pub(crate) fn set_post_observe_test_hook(&self, hook: Box<dyn Fn() + Send + Sync>) {
        *self.post_observe_hook.lock() = Some(hook);
    }

    /// Fire the post-observe hook, if one is installed, and clear it: a
    /// one-shot hook that never fires twice for the same test.
    ///
    /// Takes the `Box` out of the mutex (dropping the guard) before calling
    /// it: the hook itself may re-enter
    /// `observe_in_generation_with_observations` on a sibling key, which
    /// calls this same method again from the same thread, and the take
    /// leaves nothing installed for that nested call to re-fire.
    #[cfg(test)]
    pub(crate) fn fire_post_observe_test_hook(&self) {
        let hook = self.post_observe_hook.lock().take();
        if let Some(hook) = hook {
            hook();
        }
    }

    /// No-op when not testing.
    #[cfg(not(test))]
    #[inline]
    pub(crate) const fn fire_post_observe_test_hook(&self) {}

    /// Record a negative observation on behalf of `generation`.
    ///
    /// Returns [`GenerationOutcome::FieldNamespace`] when the stored key would
    /// sit in the envelope-field namespace; see [`Self::observe`].
    ///
    /// Does not check the learning admission lifetime; crate code teaches
    /// through the stamped doors that take a `LearningAdmission` instead.
    pub fn observe_in_generation(
        &self,
        generation: u64,
        key: LearnKey<'_>,
        evidence: NegativeEvidence<'_>,
        now: Instant,
    ) -> GenerationOutcome<ObserveOutcome> {
        self.learn(
            LearnGate::InGeneration(generation),
            LearnTarget::Screened(key),
            evidence,
            now,
        )
        .map_value(|(outcome, _)| outcome)
    }

    /// [`Self::observe`] without the namespace refusal, for tests that plant a
    /// field-namespace entry under a bare lane no field identity can carry.
    #[cfg(test)]
    pub(crate) fn observe_any_key_for_tests(
        &self,
        key: LearnKey<'_>,
        evidence: NegativeEvidence<'_>,
        now: Instant,
    ) -> ObserveOutcome {
        let target = LearnTarget::Unscreened(key);
        unrefusable(self.learn(LearnGate::Ungated, target, evidence, now))
    }

    /// [`Self::observe_in_generation`] without the namespace refusal; see
    /// [`Self::observe_any_key_for_tests`].
    #[cfg(test)]
    pub(crate) fn observe_any_key_in_generation_for_tests(
        &self,
        generation: u64,
        key: LearnKey<'_>,
        evidence: NegativeEvidence<'_>,
        now: Instant,
    ) -> GenerationOutcome<ObserveOutcome> {
        let gate = LearnGate::InGeneration(generation);
        self.learn(gate, LearnTarget::Unscreened(key), evidence, now)
            .map_value(|(outcome, _)| outcome)
    }

    /// [`Self::observe_in_generation`], additionally reporting the entry's
    /// resulting observation count from INSIDE the same critical section the
    /// mutation ran under.
    ///
    /// A caller that needs the post-mutation count for an emitted event (for
    /// example a ledger row's `observations` field) must read it before the
    /// guard releases: a second, unguarded `snapshot()` call after this
    /// method returns could race a concurrent purge or sibling mutation on
    /// the same key and report a count the committing mutation never
    /// produced.
    ///
    /// Refuses a field-namespace key exactly as [`Self::observe_in_generation`]
    /// does; a field verdict goes through
    /// [`Self::observe_field_verdict_in_generation`].
    #[cfg(test)]
    pub(crate) fn observe_in_generation_with_observations(
        &self,
        generation: u64,
        key: LearnKey<'_>,
        evidence: NegativeEvidence<'_>,
        now: Instant,
    ) -> GenerationOutcome<(ObserveOutcome, u32)> {
        self.observe_counted_in_generation(generation, LearnTarget::Screened(key), evidence, now)
    }

    /// [`Self::observe_in_generation_with_observations`] for a field verdict,
    /// keyed by its minted identity.
    #[cfg(any(test, feature = "test-utils"))]
    pub(crate) fn observe_field_verdict_in_generation(
        &self,
        generation: u64,
        key: &FieldVerdictKey,
        evidence: NegativeEvidence<'_>,
        now: Instant,
    ) -> GenerationOutcome<(ObserveOutcome, u32)> {
        let target = LearnTarget::Unscreened(LearnKey::field_verdict(key));
        self.observe_counted_in_generation(generation, target, evidence, now)
    }

    #[cfg(any(test, feature = "test-utils"))]
    fn observe_counted_in_generation(
        &self,
        generation: u64,
        target: LearnTarget<'_>,
        evidence: NegativeEvidence<'_>,
        now: Instant,
    ) -> GenerationOutcome<(ObserveOutcome, u32)> {
        self.observe_counted_checked(LearnGate::InGeneration(generation), target, evidence, now)
            .unwrap_or(GenerationOutcome::Stale)
    }

    fn observe_counted_checked(
        &self,
        gate: LearnGate,
        target: LearnTarget<'_>,
        evidence: NegativeEvidence<'_>,
        now: Instant,
    ) -> Result<GenerationOutcome<(ObserveOutcome, u32)>, LearningClosed> {
        let result = self.learn_checked(gate, target, evidence, now)?;
        if result == GenerationOutcome::FieldNamespace {
            return Ok(result);
        }
        // `learn` has already released every lock it took by the time it
        // returns, so this fires with no lock held: the exact point a test
        // needs to run a sibling mutation on the same key and prove THIS
        // call's captured `observations` survives it unread-back.
        self.fire_post_observe_test_hook();
        Ok(result)
    }

    /// Record a positive observation on behalf of `generation`, with the same
    /// staleness rule and the same field-namespace refusal as
    /// [`Self::observe_in_generation`].
    ///
    /// Does not check the learning admission lifetime; crate code teaches
    /// through the stamped doors that take a `LearningAdmission` instead.
    pub fn observe_positive_in_generation(
        &self,
        generation: u64,
        key: LearnKey<'_>,
        source: EvidenceSource,
        evidence_class: Option<&str>,
        now: Instant,
    ) -> GenerationOutcome<PositiveOutcome> {
        let target = LearnTarget::Screened(key);
        let evidence = PositiveEvidence {
            source,
            evidence_class,
            order: PositiveOrder::Unordered,
        };
        self.learn(LearnGate::InGeneration(generation), target, evidence, now)
            .map_value(|(outcome, _)| outcome)
    }

    /// Settle an admitted beta re-probe the upstream ACCEPTED, on behalf of
    /// `generation`: replace the resident negative with a verified positive in
    /// one guarded mutation.
    ///
    /// Unlike [`Self::observe_positive_in_generation`], a resident negative does
    /// not suppress this: the re-probe IS that negative's lifecycle settling,
    /// the same authority under which a success settlement removes it. Removing
    /// and then inserting in two calls would expose a window with neither
    /// verdict, and stamp two incarnations for one transition.
    ///
    /// `Recorded` when the key now holds a positive it did not hold before (a
    /// replaced negative, or no entry); `Refreshed` when a positive already
    /// resided. [`GenerationOutcome::FieldNamespace`] when the key is or
    /// normalizes into the envelope-field namespace.
    ///
    /// Does not check the learning admission lifetime; crate code teaches
    /// through the stamped doors that take a `LearningAdmission` instead.
    pub fn observe_accepted_beta_in_generation(
        &self,
        generation: u64,
        state_key: &str,
        feature_key_raw: &str,
        provider_kind: &str,
        now: Instant,
    ) -> GenerationOutcome<PositiveOutcome> {
        let target = LearnTarget::Screened(LearnKey {
            state_key,
            feature_key_raw,
            provider_kind,
        });
        let evidence = AcceptedBetaEvidence {
            source: EvidenceSource::Live,
        };
        self.learn(LearnGate::InGeneration(generation), target, evidence, now)
            .map_value(|(outcome, _)| outcome)
    }

    /// Replay an accepted-beta row: the same replacement as
    /// [`Self::observe_accepted_beta_in_generation`], without a generation, so a
    /// rebuilt registry ends where the live one did rather than letting the
    /// earlier negative suppress the later positive.
    ///
    /// `PositiveOutcome::Refused`, with nothing stored, for a field-namespace
    /// key, as [`Self::observe_positive`].
    pub fn replay_accepted_beta(
        &self,
        state_key: &str,
        feature_key_raw: &str,
        provider_kind: &str,
        source: EvidenceSource,
        now: Instant,
    ) -> PositiveOutcome {
        let target = LearnTarget::Screened(LearnKey {
            state_key,
            feature_key_raw,
            provider_kind,
        });
        let evidence = AcceptedBetaEvidence { source };
        screened_positive(self.learn(LearnGate::Ungated, target, evidence, now))
    }

    /// Replace a resident negative for `key` with a verified accepted-beta
    /// positive, on already-held guards.
    fn accept_beta_in(
        &self,
        entries: &mut BTreeMap<RegistryKey, LearnedEntry>,
        leased: &std::collections::HashSet<RegistryKey>,
        key: &RegistryKey,
        source: EvidenceSource,
        now: Instant,
    ) -> PositiveOutcome {
        if entries
            .get(key)
            .is_some_and(|entry| entry.verdict == EntryVerdict::Negative)
        {
            entries.remove(key);
        }
        let evidence = PositiveEvidence {
            source,
            evidence_class: Some(routectl_core::capability::BETA_ACCEPTED),
            order: PositiveOrder::Appended,
        };
        self.observe_positive_in(entries, leased, key, evidence, now)
    }

    /// The routing decision for `generation`, or `None` when that generation
    /// may not read this key.
    ///
    /// `None` means STALE, not "allow": a caller holding a superseded Router
    /// must fall through to its ordinary no-verdict path rather than route on
    /// catalog truth the reload replaced.
    #[cfg(test)]
    pub(crate) fn acting_negative_in_generation(
        &self,
        generation: u64,
        state_key: &str,
        feature_key_raw: &str,
        provider_kind: &str,
        now: Instant,
    ) -> Option<(RoutingDecision, u64)> {
        match self.guarded_read(
            generation,
            state_key,
            feature_key_raw,
            provider_kind,
            |entries, _leased| {
                let key = Self::make_key(state_key, feature_key_raw, provider_kind);
                self.acting_negative_for_in(entries, &key, now).0
            },
        ) {
            // A read reports the resident entry's own metadata; `Reserved` and
            // `Stale` are both refusals and answer `None`, so a caller cannot act
            // on a key a purge has captured.
            GenerationOutcome::Applied {
                value, generation, ..
            } => Some((value, generation)),
            GenerationOutcome::Stale
            | GenerationOutcome::Reserved
            | GenerationOutcome::Exhausted
            | GenerationOutcome::FieldNamespace => None,
        }
    }

    /// A beta flag's or feature key's learned verdict for `generation`, in ONE
    /// guarded read, or `None` when that generation may not read the key or a
    /// purge holds it.
    ///
    /// Folds the acting-negative decision and the verified-positive check into
    /// a single acquisition: `guarded_keyed` takes `entries` for write, so two
    /// separate reads per key would double that contention on the dispatch
    /// path. Under [`ProbeClaim::Forgo`] a lapsed negative stays
    /// [`BetaLaneReading::ActingNegative`] and its slot is left free.
    pub(crate) fn beta_reading_in_generation(
        &self,
        generation: u64,
        state_key: &str,
        feature_key_raw: &str,
        provider_kind: &str,
        claim: ProbeClaim,
        now: Instant,
    ) -> Option<(BetaLaneReading, u64)> {
        match self.guarded_read(
            generation,
            state_key,
            feature_key_raw,
            provider_kind,
            |entries, _leased| {
                let key = Self::make_key(state_key, feature_key_raw, provider_kind);
                // No resident entry decides nothing and claims nothing, so
                // reading the source first changes no decision.
                let Some(source) = entries.get(&key).map(|entry| entry.source) else {
                    return BetaLaneReading::NoVerdict;
                };
                let (decision, granted) = match claim {
                    ProbeClaim::Claim => self.acting_negative_for_in(entries, &key, now),
                    ProbeClaim::Forgo => (Self::unclaimed_decision_in(entries, &key), None),
                    ProbeClaim::Peek => (self.peeked_decision_in(entries, &key, now), None),
                };
                match decision {
                    RoutingDecision::RouteAway { signal, phase } => {
                        BetaLaneReading::ActingNegative {
                            phase,
                            tier: signal,
                            source,
                        }
                    }
                    RoutingDecision::ProbeAdmitted => match granted {
                        Some(claim) => BetaLaneReading::ProbeAdmitted { source, claim },
                        None => BetaLaneReading::ProbeFree { source },
                    },
                    RoutingDecision::Allow if Self::is_verified_working_in(entries, &key) => {
                        BetaLaneReading::VerifiedPositive { source }
                    }
                    RoutingDecision::Allow => BetaLaneReading::NoVerdict,
                }
            },
        ) {
            GenerationOutcome::Applied {
                value, generation, ..
            } => Some((value, generation)),
            GenerationOutcome::Stale
            | GenerationOutcome::Reserved
            | GenerationOutcome::Exhausted
            | GenerationOutcome::FieldNamespace => None,
        }
    }

    /// [`Self::acting_negative_for_in`]'s decision without the claim:
    /// `ProbeAdmitted` here means the negative has lapsed and its slot is
    /// free, and the slot is left exactly as it was.
    fn peeked_decision_in(
        &self,
        entries: &BTreeMap<RegistryKey, LearnedEntry>,
        key: &RegistryKey,
        now: Instant,
    ) -> RoutingDecision {
        let Some(entry) = entries.get(key).filter(|entry| entry.is_acting()) else {
            return RoutingDecision::Allow;
        };
        let decision = entry.acting_decision();
        if matches!(decision, RoutingDecision::Allow)
            || !entry.has_lapsed(self.field_repair_table(), key, now)
            || entry.claim.is_some()
        {
            decision
        } else {
            RoutingDecision::ProbeAdmitted
        }
    }

    /// The resident entry's routing decision with its decay ignored, so a
    /// lapsed negative still routes away and no re-probe slot is touched.
    fn unclaimed_decision_in(
        entries: &BTreeMap<RegistryKey, LearnedEntry>,
        key: &RegistryKey,
    ) -> RoutingDecision {
        entries
            .get(key)
            .filter(|entry| entry.is_acting())
            .map_or(RoutingDecision::Allow, LearnedEntry::acting_decision)
    }

    /// Reserve `(state_key, feature_key)` for an operator purge: capture the
    /// resident entry and take the key's lease.
    ///
    /// `_generation` names the Router generation the purge arrived through. It
    /// gates nothing: no learned key is catalog-scoped, so a purge through a
    /// superseded Router reserves the same key the published one would.
    ///
    /// The entry is LEFT RESIDENT. Nothing is removed until
    /// [`Self::finalize_purge`], which the caller reaches only after its durable
    /// clear has committed -- so a purge that fails to persist leaves both memory
    /// and the ledger exactly as they were, and the operator is told it failed.
    /// The alternative (remove now, re-insert on failure) has to reconstruct the
    /// entry from a capture, and any drift in that reconstruction is itself a
    /// silent mutation.
    ///
    /// Takes the documented locks in the documented order, once, top to bottom,
    /// so a boundary transition cannot land between the pending-boundary check and
    /// the capture. Returns while still holding nothing: the caller awaits SQLite with
    /// no registry lock held, which is the whole point of splitting prepare from
    /// finalize.
    pub fn prepare_purge(
        &self,
        _generation: u64,
        state_key: &str,
        feature_key_raw: &str,
        provider_kind: &str,
    ) -> PurgePreparation {
        let key = Self::make_key(state_key, feature_key_raw, provider_kind);
        let active = self.generation.read();
        self.note_acquired("generation");
        let pending = self.pending_generation.read();
        self.note_acquired("pending_generation");
        // An ADMITTED-BUT-UNSETTLED boundary refuses the purge, in the same
        // acquisition as the generation read above. A purge admitted now would
        // commit its clear stamped with a generation whose promotion is still
        // undecided: if the boundary then rolls back, the writer rejects that row
        // as belonging to a generation that never landed, and the operator would
        // have been told a purge succeeded on a clear nothing reads.
        //
        // BUSY rather than stale: the request is well-formed and retrying it in a
        // moment is the right move, which is not what stale means.
        if pending.is_some() {
            return PurgePreparation::Busy;
        }
        let effective = pending.map_or(*active, |r| r.generation);
        let entries = self.entries.read();
        self.note_acquired("entries");
        let Some(entry) = entries.get(&key) else {
            return self.prepare_seed_lift(key, effective);
        };
        // An admitted re-probe's settlement is the only thing that frees its
        // slot, and an open lease refuses that settlement: leasing now would
        // leave the slot claimed after a restore, with no re-probe left to
        // release it.
        if entry.claim.is_some() {
            return PurgePreparation::Busy;
        }
        let captured = entry.clone();
        let mut leases = self.purge_leases.write();
        self.note_acquired("purge_leases");
        if !leases.insert(key.clone()) {
            return PurgePreparation::Busy;
        }
        PurgePreparation::Reserved(PurgeLease {
            incarnation: captured.incarnation,
            key,
            captured: Some(captured),
            field_repair_table: self.field_repair_table(),
            generation: effective,
            leases: Arc::clone(&self.purge_leases),
            settled: false,
        })
    }

    /// The no-resident-entry half of [`Self::prepare_purge`], called with
    /// `entries` still held: lease a seeded beta cell whose seed is not yet
    /// cleared, or answer `Absent`.
    ///
    /// Only a covered cell can carry a marker, so any other absent key has
    /// nothing to lift; an already-cleared cell has nothing left to lift, and
    /// leasing it would commit a second `cleared` row for no change.
    fn prepare_seed_lift(&self, key: RegistryKey, generation: u64) -> PurgePreparation {
        if !self
            .seed_scope()
            .covers(&key.provider_kind, &key.feature_key)
        {
            return PurgePreparation::Absent;
        }
        let mut leases = self.purge_leases.write();
        self.note_acquired("purge_leases");
        if self.seed_clears.read().contains(&key) {
            return PurgePreparation::Absent;
        }
        if leases.contains(&key) {
            return PurgePreparation::Busy;
        }
        // Its own version, so the clear orders after an address change of the
        // entry and before whatever is learned next. Reserved before the lease
        // is taken: an exhausted sequence leaves nothing held.
        let Some(incarnation) = self.reserve_incarnation() else {
            return PurgePreparation::Busy;
        };
        leases.insert(key.clone());
        PurgePreparation::SeedLift(PurgeLease {
            incarnation,
            key,
            captured: None,
            field_repair_table: self.field_repair_table(),
            generation,
            leases: Arc::clone(&self.purge_leases),
            settled: false,
        })
    }

    /// Settle a seed-lift lease whose `cleared` row has committed: record the
    /// marker and release the lease.
    ///
    /// Both happen under one `entries` write guard. A marker visible while the
    /// lease is still held would let a request send the flag and then have its
    /// rejection's negative lease-refused, leaving the marker with nothing
    /// acting behind it. Holding `entries` also keeps the mark from
    /// interleaving with an address change, which drops markers under the same
    /// guard: a lift reserved before the change records none, and this returns
    /// `false`.
    pub fn finalize_seed_lift(&self, mut lease: PurgeLease) -> bool {
        let entries = self.entries.write();
        self.note_acquired("entries");
        let mut leases = self.purge_leases.write();
        self.note_acquired("purge_leases");
        let applies = !self.precedes_address(&lease.key.state_key, lease.incarnation);
        if applies {
            self.mark_seed_cleared(&lease.key);
        }
        leases.remove(&lease.key);
        drop(leases);
        drop(entries);
        lease.settled = true;
        applies
    }

    /// Whether the purge-lease set is write-lockable right now. Test-only.
    ///
    /// Exists so the atomicity test can assert the lease set is NOT available
    /// mid-mutation without blocking on it: a blocking acquire would hang the
    /// test rather than report, which is the same fact stated uselessly.
    #[cfg(test)]
    pub(crate) fn purge_leases_try_write_for_tests(&self) -> bool {
        self.purge_leases.try_write().is_some()
    }

    /// Drive the incarnation sequence to its ceiling. Test-only.
    ///
    /// The sequence cannot be exhausted by real traffic (at one mutation per
    /// nanosecond the space outlives the process by centuries), so the
    /// fail-closed branch is unreachable without this -- and an unreachable
    /// refusal that is never exercised is the kind that rots into a silent
    /// mutation.
    #[cfg(test)]
    pub(crate) fn force_incarnation_ceiling_for_tests(&self) {
        *self.next_incarnation.write() = u64::MAX;
    }

    /// A resident entry's stamped incarnation. Test-only.
    ///
    /// Widened from `cfg(test)` to include the `test-utils` feature so the
    /// crate's own gated planting seam (`plant_acting_field_verdict_for_tests`)
    /// can seed a canary state at the incarnation the import just stamped. Still
    /// absent from every release build, and still crate-internal.
    #[cfg(any(test, feature = "test-utils"))]
    pub(crate) fn resident_incarnation_for_tests(
        &self,
        state_key: &str,
        feature_key_raw: &str,
        provider_kind: &str,
    ) -> u64 {
        let key = Self::make_key(state_key, feature_key_raw, provider_kind);
        self.resident_incarnation(&key)
    }

    /// Force a resident entry's incarnation forward, WITHOUT the guard.
    ///
    /// Test-only, and it exists because nothing in production can reach the
    /// mismatch branch in `finalize_purge`: every mutation path is lease-refused,
    /// which is exactly the property that makes the branch unreachable. An
    /// unreachable safety branch that is never exercised is the kind that rots
    /// into a silent deletion, so this manufactures the divergence.
    #[cfg(test)]
    pub(crate) fn bump_incarnation_for_tests(
        &self,
        state_key: &str,
        feature_key_raw: &str,
        provider_kind: &str,
    ) {
        let key = Self::make_key(state_key, feature_key_raw, provider_kind);
        if let Some(entry) = self.entries.write().get_mut(&key) {
            entry.incarnation += 1;
        }
    }

    /// Finalize a reserved purge: remove the entry and release the lease. A
    /// removed beta key also records its seed-clear marker, as the replay of
    /// the committed `cleared` row will.
    ///
    /// Called ONLY after the durable clear has committed, so the removal and the
    /// ledger agree from this instant on. Returns whether an entry was removed:
    /// `false` when an address change of its provider entry removed it first.
    pub fn finalize_purge(&self, mut lease: PurgeLease) -> bool {
        let mut entries = self.entries.write();
        self.note_acquired("entries");
        // Removes ONLY the exact version the reservation captured. A mismatch
        // means newer state is resident under the lease -- nothing in production
        // can produce it, since every mutation path is lease-refused, so reaching
        // here is a bug. Deleting anyway would destroy a truth the operator never
        // saw and never approved removing, so the mismatch refuses instead and the
        // caller reports a failure.
        let matches = entries
            .get(&lease.key)
            .is_some_and(|entry| entry.incarnation == lease.incarnation);
        let removed = if matches {
            self.mark_seed_cleared(&lease.key);
            entries.remove(&lease.key).is_some()
        } else if self.precedes_address(&lease.key.state_key, lease.incarnation) {
            // The entry left with its provider's earlier address.
            false
        } else {
            tracing::error!(
                event = "purge_incarnation_mismatch",
                state_key = %routectl_core::sanitize_for_log(&lease.key.state_key),
                capability_key = %routectl_core::sanitize_for_log(&lease.key.feature_key),
                "a purge finalize found the entry changed under its lease; refusing to remove \
                 state the operator did not approve",
            );
            false
        };
        drop(entries);
        let mut leases = self.purge_leases.write();
        self.note_acquired("purge_leases");
        leases.remove(&lease.key);
        lease.settled = true;
        removed
    }

    /// Release a reserved purge WITHOUT removing anything: the durable clear did
    /// not commit. The entry keeps acting, unless its provider entry got another
    /// address meanwhile, which removed it.
    ///
    /// There is nothing to put back -- prepare never removed it -- which is why
    /// this path cannot restore the entry wrongly.
    pub fn restore_purge(&self, mut lease: PurgeLease) {
        let mut leases = self.purge_leases.write();
        self.note_acquired("purge_leases");
        leases.remove(&lease.key);
        lease.settled = true;
    }

    /// Remove a keyed entry on behalf of `generation` (the probe-settlement
    /// clear), under the same atomic guard.
    ///
    /// Does not check the learning admission lifetime; crate code teaches
    /// through the stamped doors that take a `LearningAdmission` instead.
    pub fn remove_keyed_in_generation(
        &self,
        generation: u64,
        state_key: &str,
        feature_key_raw: &str,
        provider_kind: &str,
    ) -> GenerationOutcome<bool> {
        self.guarded_for(
            generation,
            state_key,
            feature_key_raw,
            provider_kind,
            |entries, _leased| {
                let key = Self::make_key(state_key, feature_key_raw, provider_kind);
                Self::remove_keyed_in(entries, &key)
            },
        )
    }

    /// Remove the version of `(state_key, feature_key)` recorded under
    /// `recorded_kind` on behalf of `generation`. Returns whether it was
    /// removed.
    ///
    /// For the owner sweep, which decides from a snapshot. Only that kind's
    /// version is addressed, so a version another kind wrote is never touched.
    /// `feature_key` is the snapshot's already-normalized key; normalization is
    /// idempotent, so re-normalizing it under its own kind yields the same key.
    pub(crate) fn remove_recorded_in_generation(
        &self,
        generation: u64,
        state_key: &str,
        feature_key: &str,
        recorded_kind: &str,
    ) -> GenerationOutcome<bool> {
        self.guarded_for(
            generation,
            state_key,
            feature_key,
            recorded_kind,
            |entries, _leased| {
                let key = Self::make_key(state_key, feature_key, recorded_kind);
                Self::remove_keyed_in(entries, &key)
            },
        )
    }

    /// The generation an event produced NOW must be stamped with to survive.
    ///
    /// The pending generation when a boundary is admitted-but-uncommitted,
    /// otherwise the active one. Every producer of a ledger event asks this rather
    /// than reading `generation()` directly: an event stamped with the active
    /// generation during an admitted boundary would be older than the boundary the
    /// writer is about to commit, and would be dropped.
    ///
    /// Takes `generation` before `pending_generation`, the documented order.
    pub fn effective_persistence_generation(&self) -> u64 {
        let active = self.generation.read();
        let pending = self.pending_generation.read();
        pending.map_or(*active, |r| r.generation)
    }

    /// Install the generation a boundary has admitted.
    ///
    /// The boundary protocol installs it INSIDE [`Self::with_boundary_cut`], the
    /// only window where the install and the survivor snapshot are indivisible
    /// (the daemon itself takes no live cut). This
    /// entry point exists for tests that stage a pending generation directly;
    /// it takes `generation` before `pending_generation` like every other path.
    #[cfg(test)]
    pub(crate) fn install_pending_generation(&self, pending: u64) {
        let _generation = self.generation.read();
        let mut next = self.next_receipt_id.write();
        let id = *next;
        *next = next.saturating_add(1);
        *self.pending_generation.write() = Some(BoundaryReceipt {
            generation: pending,
            id,
        });
    }

    /// Discard an admitted-but-uncommitted generation: the boundary failed or was
    /// abandoned at shutdown. Events produced after this revert to stamping the
    /// active generation, which is still the newest committed boundary.
    ///
    /// Takes `generation` before `pending_generation`, the documented order, even
    /// though it only writes the latter.
    pub fn rollback_pending_generation(&self, receipt: &BoundaryReceipt) -> BoundarySettlement {
        let _generation = self.generation.read();
        let mut pending = self.pending_generation.write();
        if *pending != Some(*receipt) {
            tracing::warn!(
                expected_receipt = ?receipt,
                pending = ?*pending,
                "capability boundary rollback ignored: the receipt does not match"
            );
            return BoundarySettlement::StaleReceipt;
        }
        *pending = None;
        BoundarySettlement::Applied {
            generation: receipt.generation,
            pruned: 0,
        }
    }

    /// Take the boundary cut: DERIVE the next pending generation, snapshot the
    /// catalog-independent survivors, let `submit` admit them, and install the
    /// pending generation on success -- all under one acquisition of
    /// `generation -> pending_generation -> entries`, in the documented order.
    ///
    /// Returns `(outcome, pending)` so the caller knows which generation was
    /// established without re-reading it.
    ///
    /// # Why the pending generation is derived HERE
    ///
    /// A caller that read `generation()` and handed back `+ 1` computed it outside
    /// this lock, so two concurrent boundaries could derive the SAME pending value
    /// and the second would silently reuse the first's -- and even a single caller
    /// races a `commit_boundary_transition` landing between its read and this cut.
    /// The old signature also rested on an unenforced single-writer assumption
    /// (only the reload coordinator ever calls it), which nothing in the type
    /// system or this module checks. Deriving under the guard removes the
    /// assumption instead of documenting it.
    ///
    /// # Why the snapshot, admission and install are one operation
    ///
    /// The snapshot and the admission must be indivisible: an observation landing
    /// between them would be in NEITHER place -- absent from the snapshot, so
    /// never restated past the new tombstone, and written before the boundary, so
    /// invisible to the next boot. It would disappear while every individual step
    /// still looked correct.
    ///
    /// Installing the pending generation must be inside the same window, or an
    /// observation arriving between admission and installation is stamped with the
    /// pre-boundary generation and the writer drops it as older than the boundary
    /// being committed.
    ///
    /// The retired shape held `entries` in a callback that then called
    /// `install_pending_generation`, acquiring `entries -> pending_generation` --
    /// the reverse of the documented order, and so a LATENT INVERSION HAZARD
    /// against `commit_boundary_transition`, which takes them in order for
    /// writing. It was never demonstrated as a live deadlock, but a future caller
    /// holding both would have closed the cycle.
    ///
    /// `submit` must not block on I/O: it performs the (non-blocking) batch
    /// ADMISSION only, and every lock here is released before the caller awaits
    /// the writer's outcome. Holding these across SQLite would stall every
    /// dispatching request for the length of a transaction.
    ///
    /// `pending` is installed only when `admitted` reports success, so a refused
    /// admission leaves the registry byte-identical.
    pub fn with_boundary_cut<T>(
        &self,
        submit: impl FnOnce(&[RecordedLearnedEntry], u64) -> T,
        admitted: impl FnOnce(&T) -> bool,
    ) -> BoundaryCut<T> {
        // Take the receipt counter's lock in step, between pending and entries,
        // as an inner component of the pending acquisition order.
        // (It is always taken together with pending_generation, never alone.)
        // The documented order, taken once, top to bottom.
        let generation = self.generation.read();
        self.note_acquired("generation");
        let mut pending_slot = self.pending_generation.write();
        self.note_acquired("pending_generation");

        // REFUSE before any snapshot, submission or state change.
        //
        // An already-admitted boundary means two would be in flight at once, each
        // stamping events with its own generation while only one can be promoted
        // -- the loser's events are then dropped by the writer as older than the
        // winner's boundary. The previous shape advanced PAST the in-flight value
        // and allocated another, which is exactly that loss.
        if let Some(in_flight) = *pending_slot {
            tracing::warn!(
                in_flight_receipt = ?in_flight,
                "capability boundary refused: another boundary is admitted and \
                 unsettled"
            );
            return BoundaryCut::Busy {
                in_flight: in_flight.generation,
            };
        }
        // An OPEN PURGE LEASE refuses the boundary, BEFORE any snapshot,
        // submission or state change. The cut restates every catalog-independent
        // survivor past its new tombstone, and a leased entry is one an operator
        // is in the middle of removing -- restating it would re-append the verdict
        // the purge is clearing, past the boundary, where the next boot reads it.
        // So the refusal has to precede the snapshot: a captured survivor is
        // already that restatement.
        //
        // Taken in the documented order (entries then purge_leases) via a read of
        // the lease set alone, which is only ever acquired alongside entries
        // elsewhere, so no new pair is introduced.
        // `checked_add`, not saturating: at `u64::MAX` a saturating add would hand
        // back the active generation as the "next" one, and every later comparison
        // would read wrongly. Refused before the batch is built.
        let mut next_receipt_id = self.next_receipt_id.write();
        let Some(pending_gen) = generation.checked_add(1) else {
            tracing::error!(
                active_generation = *generation,
                "capability boundary generation exhausted; refusing the boundary"
            );
            return BoundaryCut::Exhausted;
        };
        // Receipt counter exhaustion: also refuse before any change.
        let Some(receipt_id) = next_receipt_id.checked_add(1) else {
            tracing::error!("capability boundary receipt counter exhausted");
            return BoundaryCut::Exhausted;
        };

        // The entries WRITE lock excludes readers too, which is what makes the
        // cut a true quiescent point rather than merely serializing writers.
        let entries = self.entries.write();
        self.note_acquired("entries");

        // An OPEN PURGE LEASE refuses the boundary. Placed AFTER the entries
        // acquisition to honour the documented order
        // (generation -> pending_generation -> entries -> purge_leases) -- taking
        // it earlier inverted that pair, which the lock-order test correctly
        // rejected. It still precedes the SNAPSHOT below, which is the property
        // that matters: the cut restates every catalog-independent survivor past
        // its new tombstone, and a leased entry is one an operator is in the
        // middle of removing, so restating it would re-append the verdict the
        // purge is clearing -- past the boundary, where the next boot reads it. A
        // captured survivor is already that restatement, so nothing may be
        // captured first.
        let leased = self.purge_leases.read();
        self.note_acquired("purge_leases");
        if !leased.is_empty() {
            let open = leased.len();
            drop(leased);
            tracing::warn!(
                open_purge_leases = open,
                "capability boundary refused: an operator purge holds a key's lease, and \
                 restating survivors now could re-append the verdict it is clearing"
            );
            return BoundaryCut::Busy {
                in_flight: *generation,
            };
        }
        drop(leased);

        let survivors: Vec<RecordedLearnedEntry> = entries
            .iter()
            .map(|(key, entry)| Self::recorded_row(self.field_repair_table(), key, entry))
            .collect();

        let outcome = submit(&survivors, pending_gen);
        if !admitted(&outcome) {
            // The batch was NOT queued. No receipt is allocated, no pending state
            // installed, and the caller has no settlement obligation. The receipt
            // counter stays untouched so a retry does not waste IDs.
            return BoundaryCut::Rejected { outcome };
        }
        let receipt = BoundaryReceipt {
            generation: pending_gen,
            id: receipt_id,
        };
        *pending_slot = Some(receipt);
        *next_receipt_id = receipt_id;
        BoundaryCut::Taken { outcome, receipt }
    }

    /// Resident entry count, or `None` when the entries lock is held for writing.
    ///
    /// A non-blocking probe for the boundary-cut exclusion test: called from
    /// inside the cut it must return `None`, which is direct evidence the cut
    /// still holds the write lock. A blocking read there would deadlock and prove
    /// nothing.
    #[cfg(test)]
    pub(crate) fn try_entry_count(&self) -> Option<usize> {
        self.entries.try_read().map(|entries| entries.len())
    }

    /// Promote the admitted pending generation, keeping every entry and
    /// seed-clear marker: no key is catalog-scoped, so `pruned` is always 0.
    ///
    /// Takes `generation -> pending_generation -> entries`, the cut's own order,
    /// and holds the `entries` write lock across the promotion.
    pub fn commit_boundary_transition(&self, receipt: &BoundaryReceipt) -> BoundarySettlement {
        let mut generation = self.generation.write();
        self.note_acquired("generation");
        let mut pending = self.pending_generation.write();
        self.note_acquired("pending_generation");

        // Bound to the receipt, BEFORE the entries lock and before any mutation: a
        // mismatched receipt belongs to a boundary already settled, and promoting
        // it would move the generation on behalf of a different boundary and prune
        // entries no committed batch accounted for.
        if *pending != Some(*receipt) {
            tracing::warn!(
                expected_receipt = ?receipt,
                pending = ?*pending,
                active_generation = *generation,
                "capability boundary commit ignored: the receipt does not match"
            );
            return BoundarySettlement::StaleReceipt;
        }
        // The promotion must be a STRICT ADVANCE. A pending value at or below the
        // active generation would move the counter backwards or leave it still,
        // and then events already stamped with the active generation would read as
        // belonging to the new boundary. Only reachable through a hand-installed
        // value, so it is refused rather than allowed to corrupt the counter.
        if receipt.generation <= *generation {
            tracing::error!(
                active_generation = *generation,
                rejected_receipt = ?receipt,
                "pending capability generation did not strictly advance; refusing \
                 the transition"
            );
            *pending = None;
            return BoundarySettlement::StaleReceipt;
        }

        // Held to the end, so no entries reader observes the generation
        // mid-promotion.
        let _entries = self.entries.write();
        self.note_acquired("entries");
        *pending = None;
        *generation = receipt.generation;
        BoundarySettlement::Applied {
            generation: *generation,
            pruned: 0,
        }
    }

    /// The decay state of an entry for `generation`, or `None` when that
    /// generation may not read the key.
    ///
    /// Validated atomically with the read, so a superseded Router cannot decide
    /// to strip on state belonging to the replacement generation.
    pub fn negative_state_in_generation(
        &self,
        generation: u64,
        state_key: &str,
        feature_key_raw: &str,
        provider_kind: &str,
        now: Instant,
    ) -> Option<(NegativeState, u64)> {
        match self.guarded_read(
            generation,
            state_key,
            feature_key_raw,
            provider_kind,
            |entries, _leased| {
                let key = Self::make_key(state_key, feature_key_raw, provider_kind);
                Self::negative_state_in(self.field_repair_table(), entries, &key, now)
            },
        ) {
            // A read reports the resident entry's own metadata; `Reserved` and
            // `Stale` are both refusals and answer `None`, so a caller cannot act
            // on a key a purge has captured.
            GenerationOutcome::Applied {
                value, generation, ..
            } => Some((value, generation)),
            GenerationOutcome::Stale
            | GenerationOutcome::Reserved
            | GenerationOutcome::Exhausted
            | GenerationOutcome::FieldNamespace => None,
        }
    }

    /// Every resident FIELD-namespace entry's acting incarnation, under ONE
    /// acquisition of the guards.
    ///
    /// # Why a bulk projection exists at all
    ///
    /// [`Self::field_acting_incarnation_in_generation`] is the per-key read, and it
    /// goes through `guarded_read`, which takes `entries.write()` -- an EXCLUSIVE
    /// lock, because the guarded primitive is shared with the mutating paths that
    /// need lease-awareness in the same critical section. That is right for a
    /// dispatch asking about one key. It is wrong for a STATUS read that asks about
    /// every key: a deployment with a thousand resident verdicts would take a
    /// thousand exclusive locks per poll, on the same lock every dispatch needs,
    /// every few seconds.
    ///
    /// So this answers the same question for all of them at once. One acquisition,
    /// one consistent instant, and the projection is READ-ONLY: it mints no
    /// incarnation, takes no lease, and mutates no entry -- which is what makes a
    /// single shared acquisition sound here where the per-key primitive needs an
    /// exclusive one.
    ///
    /// `current_kind` resolves the kind a lane's reader has today (the Router's
    /// resolver). Only the version recorded under that kind is reported, the
    /// same version a per-key acting read under that kind selects, so status
    /// never reports acting a verdict no dispatch would act on and each
    /// `(lane, capability)` maps to at most one incarnation.
    pub(crate) fn field_acting_incarnations<'k>(
        &self,
        now: Instant,
        current_kind: impl Fn(&str) -> &'k str,
    ) -> HashMap<(String, String), u64> {
        // A field key is catalog-INDEPENDENT, so the generation gate admits it
        // unconditionally -- which is why no generation reading is compared here. The
        // two COHERENCE guards are still TAKEN, and only those two: `entries` holds
        // the rows and `purge_leases` decides which of them a purge has captured, so a
        // row admitted here while its lease was taken would be one this projection
        // reports acting and a dispatch refuses. Taken in the documented order
        // (`entries` before `purge_leases`), which is what makes a concurrent
        // `prepare_purge` -- taking the same two in the same order -- unable to
        // interleave with a boundary that is landing.
        //
        // The generation locks are NOT taken. An earlier version acquired and
        // immediately dropped them, claiming ordering; that was false twice over --
        // a lock released before the read orders nothing, and a field key is
        // catalog-generation independent so there was no admission to order anyway.
        let table = self.field_repair_table();
        let entries = self.shared_entries();
        let leases = self.shared_leases();
        entries
            .iter()
            .filter(|(key, _)| key.provider_kind == current_kind(&key.state_key))
            .filter(|(key, _)| Self::field_verdict_acts_in(table, &entries, &leases, key, now))
            .map(|(key, entry)| {
                (
                    // The registry's own key type is private, so the projection
                    // hands back its two normalized halves -- which is what a
                    // caller outside this module keys on anyway.
                    (key.state_key.clone(), key.feature_key.clone()),
                    entry.incarnation,
                )
            })
            .collect()
    }

    /// The resident entry's own incarnation AND its provenance when it is
    /// currently ACTING under `generation`, or `None` when it is absent, lapsed,
    /// or the generation may not read the key.
    ///
    /// The incarnation is distinct from the barrier-generation `u64`
    /// [`Self::negative_state_in_generation`] returns: this is the entry's OWN
    /// incarnation, the value a canary-quorum snapshot is seeded and compared
    /// against, so a stale canary state left over from a since-relearned
    /// incarnation can never be read as backing the current verdict.
    ///
    /// The PROVENANCE rides along out of the same guarded acquisition rather
    /// than through a second read, and that is load-bearing rather than tidy: a
    /// caller reporting which evidence authorized a rewrite must report the
    /// evidence of the incarnation it acted on. A separate snapshot could
    /// straddle a clear-and-relearn and pair this incarnation's number with the
    /// next lifecycle's phase and source, which is precisely the
    /// misattribution an operator would act on.
    pub(crate) fn field_acting_facts_in_generation(
        &self,
        generation: u64,
        state_key: &str,
        feature_key_raw: &str,
        provider_kind: &str,
        now: Instant,
    ) -> Option<FieldActingFacts> {
        match self.guarded_read(
            generation,
            state_key,
            feature_key_raw,
            provider_kind,
            |entries, _leased| {
                let key = Self::make_key(state_key, feature_key_raw, provider_kind);
                let state = Self::negative_state_in(self.field_repair_table(), entries, &key, now);
                (
                    state,
                    entries.get(&key).map(|e| FieldActingFacts {
                        incarnation: e.incarnation,
                        tier: e.signal,
                        phase: e.phase,
                        source: e.source,
                    }),
                )
            },
        ) {
            GenerationOutcome::Applied {
                value: (NegativeState::Acting, Some(facts)),
                ..
            } => Some(facts),
            _ => None,
        }
    }

    /// Lapse an entry into a single re-probe on behalf of `generation`, under
    /// the same atomic guard.
    pub fn expire_keyed_in_generation(
        &self,
        generation: u64,
        state_key: &str,
        feature_key_raw: &str,
        provider_kind: &str,
        now: Instant,
    ) -> GenerationOutcome<bool> {
        self.guarded_for(
            generation,
            state_key,
            feature_key_raw,
            provider_kind,
            |entries, _leased| {
                let key = Self::make_key(state_key, feature_key_raw, provider_kind);
                Self::expire_keyed_in(entries, &key, now)
            },
        )
    }

    /// Settle a re-probe on behalf of `generation`, under the same atomic guard.
    ///
    /// Does not check the learning admission lifetime; crate code teaches
    /// through the stamped doors that take a `LearningAdmission` instead.
    pub fn record_probe_outcome_in_generation(
        &self,
        generation: u64,
        state_key: &str,
        feature_key_raw: &str,
        provider_kind: &str,
        outcome: ProbeOutcome,
        now: Instant,
    ) -> GenerationOutcome<()> {
        self.guarded_for(
            generation,
            state_key,
            feature_key_raw,
            provider_kind,
            |entries, _leased| {
                let key = Self::make_key(state_key, feature_key_raw, provider_kind);
                self.record_probe_outcome_in(entries, &key, outcome, ClaimRelease::Any, now);
            },
        )
    }

    /// True when `feature_key` is verified-working for `generation`, or `None`
    /// when that generation may not read the key.
    pub fn is_verified_working_in_generation(
        &self,
        generation: u64,
        state_key: &str,
        feature_key_raw: &str,
        provider_kind: &str,
        _now: Instant,
    ) -> Option<bool> {
        match self.guarded_read(
            generation,
            state_key,
            feature_key_raw,
            provider_kind,
            |entries, _leased| {
                let key = Self::make_key(state_key, feature_key_raw, provider_kind);
                Self::is_verified_working_in(entries, &key)
            },
        ) {
            GenerationOutcome::Applied { value, .. } => Some(value),
            // Both refusals answer `None`: a caller must not read through a
            // generation it does not own, nor act on a key a purge has captured.
            GenerationOutcome::Stale
            | GenerationOutcome::Reserved
            | GenerationOutcome::Exhausted
            | GenerationOutcome::FieldNamespace => None,
        }
    }

    /// Build the map key, normalizing the raw capability key so an insert
    /// and a later lookup meet on identical strings.
    fn make_key(state_key: &str, feature_key_raw: &str, provider_kind: &str) -> RegistryKey {
        RegistryKey {
            state_key: state_key.to_string(),
            provider_kind: provider_kind.to_string(),
            feature_key: normalize_capability_key(feature_key_raw, provider_kind),
        }
    }

    /// Apply a fresh observation to an entry that already exists.
    fn observe_existing(
        &self,
        entry: &mut LearnedEntry,
        tier: SignalTier,
        now: Instant,
    ) -> ObserveOutcome {
        // An already-acting entry (self-identifying, or a confirmed
        // inferred) is simply reconfirmed: refresh the negative and keep
        // acting.
        if entry.is_acting() {
            entry.observations = entry.observations.saturating_add(1);
            entry.last_seen = now;
            entry.expires_at = now + self.decay();
            if matches!(tier, SignalTier::SelfIdentifying) {
                entry.signal = SignalTier::SelfIdentifying;
                entry.consecutive_failed_probes = 0;
            }
            return ObserveOutcome::Acting;
        }

        // Otherwise the entry is a pending inferred signal awaiting
        // corroboration.
        match tier {
            SignalTier::SelfIdentifying => {
                // A self-identifying signal supersedes the pending inference
                // and acts at once.
                entry.signal = SignalTier::SelfIdentifying;
                entry.observations = entry.observations.saturating_add(1);
                entry.last_seen = now;
                entry.expires_at = now + self.decay();
                entry.consecutive_failed_probes = 0;
                ObserveOutcome::Acting
            }
            SignalTier::Inferred => {
                let within_window =
                    now.saturating_duration_since(entry.first_seen) <= self.inferred_window();
                if within_window {
                    entry.observations = 2;
                    entry.last_seen = now;
                    entry.expires_at = now + self.decay();
                    ObserveOutcome::Acting
                } else {
                    // The confirming observation arrived too late: reset to a
                    // fresh pending observation.
                    entry.observations = 1;
                    entry.first_seen = now;
                    entry.last_seen = now;
                    entry.expires_at = now;
                    ObserveOutcome::Pending
                }
            }
        }
    }

    /// Build a brand-new entry for a first observation. `source` attributes
    /// the evidence (a real in-flight request or a routectl-issued probe);
    /// `phase` is the caller's attribution.
    fn fresh_entry(
        &self,
        tier: SignalTier,
        phase: FailurePhase,
        source: EvidenceSource,
        evidence_class: Option<&str>,
        now: Instant,
    ) -> (LearnedEntry, ObserveOutcome) {
        let (expires_at, outcome) = match tier {
            // Self-identifying acts immediately; stamp the decay window.
            SignalTier::SelfIdentifying => (now + self.decay(), ObserveOutcome::Acting),
            // Inferred starts pending; no decay window until it is confirmed.
            SignalTier::Inferred => (now, ObserveOutcome::Pending),
        };
        let entry = LearnedEntry {
            // Stamped by `allocate_incarnation` under the same guard as the
            // insert; a constructor reaching for the counter itself would
            // allocate outside that guard.
            incarnation: 0,
            verdict: EntryVerdict::Negative,
            signal: tier,
            observations: 1,
            first_seen: now,
            last_seen: now,
            expires_at,
            claim: None,
            consecutive_failed_probes: 0,
            phase,
            source,
            evidence_class: evidence_class.map(str::to_string),
        };
        (entry, outcome)
    }

    /// Build a brand-new VerifiedWorking positive: self-identifying
    /// (structural proof acts on a single observation), phase F3 (the
    /// positive-detection phase). `source` attributes the evidence.
    /// `expires_at` is set to `now` but carries no decay meaning --
    /// `is_expired` excludes a positive, so it never lapses into a re-probe.
    fn fresh_positive(
        source: EvidenceSource,
        evidence_class: Option<&str>,
        now: Instant,
    ) -> LearnedEntry {
        LearnedEntry {
            // See `fresh_negative`: stamped by the guard, not here.
            incarnation: 0,
            verdict: EntryVerdict::Verified,
            signal: SignalTier::SelfIdentifying,
            observations: 1,
            first_seen: now,
            last_seen: now,
            expires_at: now,
            claim: None,
            consecutive_failed_probes: 0,
            phase: FailurePhase::F3,
            source,
            evidence_class: evidence_class.map(str::to_string),
        }
    }

    /// Free capacity for inserting the absent `key`: first the per-lane beta
    /// bound, then the global cap. Returns `false`, having touched nothing,
    /// when the lane bound refuses the key; the caller must then not insert.
    ///
    /// The lane bound runs first so a beta insert at its lane's bound replaces
    /// one of that lane's beta entries rather than reaching the global cap,
    /// where the oldest victim could be any lane's non-beta fact.
    #[must_use]
    fn make_room_for(
        &self,
        map: &mut BTreeMap<RegistryKey, LearnedEntry>,
        leased: &std::collections::HashSet<RegistryKey>,
        key: &RegistryKey,
    ) -> bool {
        if !Self::admit_to_beta_lane(map, leased, key) {
            return false;
        }
        self.evict_if_full(map, leased);
        true
    }

    /// Whether the absent `key` may be inserted under the per-lane beta bound.
    ///
    /// A non-beta key, or a beta key whose `(state_key, provider_kind)` holds
    /// fewer than [`MAX_BETA_ENTRIES_PER_LANE`] beta entries, is admitted
    /// untouched. At the bound, that lane and kind's beta entry with the
    /// fewest `observations` is evicted with the `evict` WARN and the key is
    /// admitted; among equals, the one with the latest `first_seen` goes. A
    /// burst of new single-observation flags therefore replaces its own
    /// members while any remain, not an entry seen more often. Not
    /// `last_seen` for the tie: a re-probe refreshes it, so an established
    /// entry would look as young as the burst displacing it.
    ///
    /// Leased entries count toward the bound but are never the victim, for the
    /// reason [`Self::evict_if_full`] gives. With every candidate leased the
    /// key is refused with a `beta_lane_cap_leased` WARN: the bound is hard,
    /// and admitting the key could otherwise reach the global cap and evict an
    /// unrelated lane's fact.
    fn admit_to_beta_lane(
        map: &mut BTreeMap<RegistryKey, LearnedEntry>,
        leased: &std::collections::HashSet<RegistryKey>,
        key: &RegistryKey,
    ) -> bool {
        if !capability_key_is_beta(&key.feature_key) {
            return true;
        }
        let lane_start = RegistryKey {
            state_key: key.state_key.clone(),
            provider_kind: key.provider_kind.clone(),
            feature_key: String::new(),
        };
        let lane_betas = || {
            map.range(&lane_start..)
                .take_while(|(resident, _)| {
                    resident.state_key == key.state_key
                        && resident.provider_kind == key.provider_kind
                })
                .filter(|(resident, _)| capability_key_is_beta(&resident.feature_key))
        };
        if lane_betas().count() < MAX_BETA_ENTRIES_PER_LANE {
            return true;
        }
        let victim = lane_betas()
            .filter(|(resident, _)| !leased.contains(*resident))
            .min_by_key(|(_, entry)| (entry.observations, std::cmp::Reverse(entry.first_seen)))
            .map(|(resident, _)| resident.clone());
        let Some(victim) = victim else {
            tracing::warn!(
                event = "evict",
                reason = "beta_lane_cap_leased",
                state_key = %routectl_core::sanitize_for_log(&key.state_key),
                capability_key = %key.feature_key,
                max_beta_entries_per_lane = MAX_BETA_ENTRIES_PER_LANE,
                "learned-capability lane at its beta-flag cap with every beta entry leased; refused the new beta entry",
            );
            return false;
        };
        tracing::warn!(
            event = "evict",
            reason = "beta_lane_cap",
            state_key = %routectl_core::sanitize_for_log(&victim.state_key),
            capability_key = %victim.feature_key,
            max_beta_entries_per_lane = MAX_BETA_ENTRIES_PER_LANE,
            "learned-capability lane at its beta-flag cap; evicted the lane's least-observed beta entry",
        );
        map.remove(&victim);
        true
    }

    /// Evict the entry with the oldest `last_seen` when the map is at cap,
    /// emitting a structured WARN. A safety valve, not a cache policy.
    ///
    /// Takes the leased-key set BY REFERENCE rather than acquiring
    /// `purge_leases` itself: every caller already holds it (either directly,
    /// or via [`Self::guarded_keyed`]'s single critical section), and a
    /// second same-thread acquisition of a `parking_lot::RwLock` read guard
    /// can deadlock if a writer is queued in between the two reads.
    fn evict_if_full(
        &self,
        map: &mut BTreeMap<RegistryKey, LearnedEntry>,
        leased: &std::collections::HashSet<RegistryKey>,
    ) {
        if map.len() < self.max_entries() {
            return;
        }
        // A LEASED key is never the victim: a purge has captured that entry and
        // is committing its clear, so evicting it would delete the captured state
        // behind the purge's back -- the finalize would then find nothing, and a
        // caller reading `removed` could not tell a completed purge from an
        // eviction.
        let victim = map
            .iter()
            .filter(|(key, _)| !leased.contains(*key))
            .min_by_key(|(_, entry)| entry.last_seen)
            .map(|(key, _)| key.clone());
        if let Some(key) = victim {
            tracing::warn!(
                event = "evict",
                reason = "registry_cap",
                state_key = %routectl_core::sanitize_for_log(&key.state_key),
                capability_key = %key.feature_key,
                max_entries = self.max_entries(),
                "learned-capability registry at capacity; evicted oldest entry",
            );
            map.remove(&key);
        }
    }

    /// Capped geometric backoff window for the next re-probe: base decay
    /// doubled per consecutive failure, ceilinged at `MAX_BACKOFF_MULTIPLE`
    /// times decay, with deterministic per-key jitter bounded to
    /// `+/- decay / JITTER_DIVISOR`.
    fn backoff_window(&self, key: &RegistryKey, consecutive_failed_probes: u32) -> Duration {
        let multiple = 2u64
            .saturating_pow(consecutive_failed_probes)
            .min(u64::from(MAX_BACKOFF_MULTIPLE)) as u32;
        let base = self.decay().saturating_mul(multiple);

        let span = (self.decay().as_nanos() / u128::from(JITTER_DIVISOR)) as i128;
        let jitter = if span == 0 {
            0
        } else {
            jitter_offset(key, consecutive_failed_probes, span)
        };
        let total = (base.as_nanos() as i128 + jitter).max(0) as u128;
        Duration::from_nanos(total.min(u128::from(u64::MAX)) as u64)
    }
}

/// Deterministic jitter in `[-span, span]` derived from the entry key and
/// consecutive-failure count. Deterministic (no RNG dependency) yet keyed,
/// so distinct entries spread their re-probes apart rather than stampeding.
fn jitter_offset(key: &RegistryKey, consecutive_failed_probes: u32, span: i128) -> i128 {
    let mut hasher = DefaultHasher::new();
    key.state_key.hash(&mut hasher);
    key.feature_key.hash(&mut hasher);
    consecutive_failed_probes.hash(&mut hasher);
    let hash = hasher.finish();

    let modulus = (2 * span + 1) as u128;
    let magnitude = (u128::from(hash) % modulus) as i128;
    magnitude - span
}

#[cfg(test)]
mod tests {
    use super::*;

    const DECAY: Duration = Duration::from_hours(48);
    const WINDOW: Duration = Duration::from_hours(1);

    fn registry() -> LearnedCapabilityRegistry {
        LearnedCapabilityRegistry::new(DECAY, WINDOW, DEFAULT_MAX_ENTRIES)
    }

    #[test]
    fn self_identifying_entry_acts_on_first_observation() {
        // Arrange
        let reg = registry();
        let t0 = Instant::now();

        // Act
        let outcome = reg.observe(
            crate::learned_capability::LearnKey {
                state_key: "nick",
                feature_key_raw: "web_search",
                provider_kind: "openai-compat",
            },
            crate::learned_capability::NegativeEvidence {
                tier: SignalTier::SelfIdentifying,
                phase: FailurePhase::F1,
                source: EvidenceSource::Live,
                evidence_class: None,
            },
            t0,
        );

        // Assert
        assert_eq!(outcome, Some(ObserveOutcome::Acting));
        assert_eq!(
            reg.acting_negative_for("nick", "web_search", "openai-compat", t0),
            RoutingDecision::RouteAway {
                signal: SignalTier::SelfIdentifying,
                phase: FailurePhase::F1,
            }
        );
    }

    #[test]
    fn inferred_first_observation_is_pending_not_acting() {
        // Arrange
        let reg = registry();
        let t0 = Instant::now();

        // Act
        let outcome = reg.observe(
            crate::learned_capability::LearnKey {
                state_key: "nick",
                feature_key_raw: "web_search",
                provider_kind: "anthropic-api",
            },
            crate::learned_capability::NegativeEvidence {
                tier: SignalTier::Inferred,
                phase: FailurePhase::F1,
                source: EvidenceSource::Live,
                evidence_class: None,
            },
            t0,
        );

        // Assert
        assert_eq!(outcome, Some(ObserveOutcome::Pending));
        assert_eq!(
            reg.acting_negative_for("nick", "web_search", "anthropic-api", t0),
            RoutingDecision::Allow
        );
    }

    #[test]
    fn inferred_second_observation_within_window_becomes_acting() {
        // Arrange
        let reg = registry();
        let t0 = Instant::now();
        reg.observe(
            crate::learned_capability::LearnKey {
                state_key: "nick",
                feature_key_raw: "web_search",
                provider_kind: "anthropic-api",
            },
            crate::learned_capability::NegativeEvidence {
                tier: SignalTier::Inferred,
                phase: FailurePhase::F1,
                source: EvidenceSource::Live,
                evidence_class: None,
            },
            t0,
        );
        let within = t0 + WINDOW / 2;

        // Act
        let outcome = reg.observe(
            crate::learned_capability::LearnKey {
                state_key: "nick",
                feature_key_raw: "web_search",
                provider_kind: "anthropic-api",
            },
            crate::learned_capability::NegativeEvidence {
                tier: SignalTier::Inferred,
                phase: FailurePhase::F1,
                source: EvidenceSource::Live,
                evidence_class: None,
            },
            within,
        );

        // Assert
        assert_eq!(outcome, Some(ObserveOutcome::Acting));
        assert_eq!(
            reg.acting_negative_for("nick", "web_search", "anthropic-api", within),
            RoutingDecision::RouteAway {
                signal: SignalTier::Inferred,
                phase: FailurePhase::F1,
            }
        );
    }

    #[test]
    fn inferred_second_observation_after_window_resets_to_pending() {
        // Arrange
        let reg = registry();
        let t0 = Instant::now();
        reg.observe(
            crate::learned_capability::LearnKey {
                state_key: "nick",
                feature_key_raw: "web_search",
                provider_kind: "anthropic-api",
            },
            crate::learned_capability::NegativeEvidence {
                tier: SignalTier::Inferred,
                phase: FailurePhase::F1,
                source: EvidenceSource::Live,
                evidence_class: None,
            },
            t0,
        );
        let after = t0 + WINDOW + Duration::from_secs(1);

        // Act
        let outcome = reg.observe(
            crate::learned_capability::LearnKey {
                state_key: "nick",
                feature_key_raw: "web_search",
                provider_kind: "anthropic-api",
            },
            crate::learned_capability::NegativeEvidence {
                tier: SignalTier::Inferred,
                phase: FailurePhase::F1,
                source: EvidenceSource::Live,
                evidence_class: None,
            },
            after,
        );

        // Assert -- reset to a fresh pending observation, not acting.
        assert_eq!(outcome, Some(ObserveOutcome::Pending));
        assert_eq!(
            reg.acting_negative_for("nick", "web_search", "anthropic-api", after),
            RoutingDecision::Allow
        );
        let snap = reg.snapshot();
        assert_eq!(snap[0].observations, 1);
        assert_eq!(snap[0].first_seen, after);
    }

    #[test]
    fn expired_negative_admits_exactly_one_probe() {
        // Arrange
        let reg = registry();
        let t0 = Instant::now();
        reg.observe(
            crate::learned_capability::LearnKey {
                state_key: "nick",
                feature_key_raw: "web_search",
                provider_kind: "openai-compat",
            },
            crate::learned_capability::NegativeEvidence {
                tier: SignalTier::SelfIdentifying,
                phase: FailurePhase::F1,
                source: EvidenceSource::Live,
                evidence_class: None,
            },
            t0,
        );
        let expired = t0 + DECAY + Duration::from_secs(1);

        // Act -- first caller claims the single probe slot.
        let first = reg.acting_negative_for("nick", "web_search", "openai-compat", expired);
        // Concurrent caller sees the claimed slot.
        let second = reg.acting_negative_for("nick", "web_search", "openai-compat", expired);

        // Assert
        assert_eq!(first, RoutingDecision::ProbeAdmitted);
        assert_eq!(
            second,
            RoutingDecision::RouteAway {
                signal: SignalTier::SelfIdentifying,
                phase: FailurePhase::F1,
            }
        );
    }

    #[test]
    fn negative_state_reads_without_claiming_the_probe_slot() {
        // Arrange
        let reg = registry();
        let t0 = Instant::now();
        reg.observe(
            crate::learned_capability::LearnKey {
                state_key: "nick",
                feature_key_raw: "web_search",
                provider_kind: "openai-compat",
            },
            crate::learned_capability::NegativeEvidence {
                tier: SignalTier::SelfIdentifying,
                phase: FailurePhase::F1,
                source: EvidenceSource::Live,
                evidence_class: None,
            },
            t0,
        );
        let expired = t0 + DECAY + Duration::from_secs(1);

        // Act -- a read of the decay state repeated twice must not consume
        // the single re-probe slot the way `acting_negative_for` does.
        let first = reg.negative_state("nick", "web_search", "openai-compat", expired);
        let second = reg.negative_state("nick", "web_search", "openai-compat", expired);

        // Assert
        assert_eq!(first, NegativeState::Lapsed);
        assert_eq!(second, NegativeState::Lapsed);
        assert_eq!(
            reg.acting_negative_for("nick", "web_search", "openai-compat", expired),
            RoutingDecision::ProbeAdmitted,
            "the slot must still be open for the first real claimant"
        );
    }

    #[test]
    fn probe_success_clears_the_entry() {
        // Arrange
        let reg = registry();
        let t0 = Instant::now();
        reg.observe(
            crate::learned_capability::LearnKey {
                state_key: "nick",
                feature_key_raw: "web_search",
                provider_kind: "openai-compat",
            },
            crate::learned_capability::NegativeEvidence {
                tier: SignalTier::SelfIdentifying,
                phase: FailurePhase::F1,
                source: EvidenceSource::Live,
                evidence_class: None,
            },
            t0,
        );
        let expired = t0 + DECAY + Duration::from_secs(1);
        assert_eq!(
            reg.acting_negative_for("nick", "web_search", "openai-compat", expired),
            RoutingDecision::ProbeAdmitted
        );

        // Act
        reg.record_probe_outcome(
            "nick",
            "web_search",
            "openai-compat",
            ProbeOutcome::Success,
            expired,
        );

        // Assert
        assert!(reg.is_empty());
        assert_eq!(
            reg.acting_negative_for("nick", "web_search", "openai-compat", expired),
            RoutingDecision::Allow
        );
    }

    #[test]
    fn probe_same_capability_rejection_backs_off_and_keeps_acting() {
        // Arrange
        let reg = registry();
        let t0 = Instant::now();
        reg.observe(
            crate::learned_capability::LearnKey {
                state_key: "nick",
                feature_key_raw: "web_search",
                provider_kind: "openai-compat",
            },
            crate::learned_capability::NegativeEvidence {
                tier: SignalTier::SelfIdentifying,
                phase: FailurePhase::F1,
                source: EvidenceSource::Live,
                evidence_class: None,
            },
            t0,
        );
        let expired = t0 + DECAY + Duration::from_secs(1);
        reg.acting_negative_for("nick", "web_search", "openai-compat", expired);

        // Act
        reg.record_probe_outcome(
            "nick",
            "web_search",
            "openai-compat",
            ProbeOutcome::SameCapabilityRejection,
            expired,
        );

        // Assert -- slot released, entry re-acts (fresh non-expired window),
        // observation count bumped.
        assert_eq!(
            reg.acting_negative_for("nick", "web_search", "openai-compat", expired),
            RoutingDecision::RouteAway {
                signal: SignalTier::SelfIdentifying,
                phase: FailurePhase::F1,
            }
        );
        assert_eq!(reg.snapshot()[0].observations, 2);
    }

    #[test]
    fn probe_other_error_releases_slot_and_leaves_entry_expired() {
        // Arrange
        let reg = registry();
        let t0 = Instant::now();
        reg.observe(
            crate::learned_capability::LearnKey {
                state_key: "nick",
                feature_key_raw: "web_search",
                provider_kind: "openai-compat",
            },
            crate::learned_capability::NegativeEvidence {
                tier: SignalTier::SelfIdentifying,
                phase: FailurePhase::F1,
                source: EvidenceSource::Live,
                evidence_class: None,
            },
            t0,
        );
        let expired = t0 + DECAY + Duration::from_secs(1);
        reg.acting_negative_for("nick", "web_search", "openai-compat", expired);

        // Act -- a transient failure must not clear the valid negative.
        reg.record_probe_outcome(
            "nick",
            "web_search",
            "openai-compat",
            ProbeOutcome::OtherError,
            expired,
        );

        // Assert -- still expired, slot free: the next request re-probes.
        assert_eq!(
            reg.acting_negative_for("nick", "web_search", "openai-compat", expired),
            RoutingDecision::ProbeAdmitted
        );
    }

    #[test]
    fn backoff_grows_geometrically_and_caps_at_ceiling() {
        // Arrange
        let decay = Duration::from_hours(1);
        let reg =
            LearnedCapabilityRegistry::new(decay, Duration::from_mins(10), DEFAULT_MAX_ENTRIES);
        let t0 = Instant::now();
        reg.observe(
            crate::learned_capability::LearnKey {
                state_key: "n",
                feature_key_raw: "web_search",
                provider_kind: "openai-compat",
            },
            crate::learned_capability::NegativeEvidence {
                tier: SignalTier::SelfIdentifying,
                phase: FailurePhase::F1,
                source: EvidenceSource::Live,
                evidence_class: None,
            },
            t0,
        );
        let now = t0 + decay + Duration::from_secs(1);

        // Act -- hammer consecutive rejections well past the cap threshold.
        for _ in 0..8 {
            reg.record_probe_outcome(
                "n",
                "web_search",
                "openai-compat",
                ProbeOutcome::SameCapabilityRejection,
                now,
            );
        }

        // Assert -- window pinned to the ceiling multiple, within jitter.
        let window = reg.snapshot()[0].expires_at.duration_since(now);
        let base = decay * MAX_BACKOFF_MULTIPLE;
        let span = decay / JITTER_DIVISOR;
        assert!(
            window >= base.saturating_sub(span),
            "window {window:?} below floor"
        );
        assert!(window <= base + span, "window {window:?} above ceiling");
    }

    #[test]
    fn backoff_jitter_stays_within_bound() {
        // Arrange -- 8h decay makes the jitter span exactly 1h.
        let decay = Duration::from_hours(8);
        let reg =
            LearnedCapabilityRegistry::new(decay, Duration::from_mins(10), DEFAULT_MAX_ENTRIES);
        let t0 = Instant::now();
        reg.observe(
            crate::learned_capability::LearnKey {
                state_key: "n",
                feature_key_raw: "web_search",
                provider_kind: "openai-compat",
            },
            crate::learned_capability::NegativeEvidence {
                tier: SignalTier::SelfIdentifying,
                phase: FailurePhase::F1,
                source: EvidenceSource::Live,
                evidence_class: None,
            },
            t0,
        );
        let now = t0 + decay + Duration::from_secs(1);

        // Act -- a single rejection: base window is 2x decay.
        reg.record_probe_outcome(
            "n",
            "web_search",
            "openai-compat",
            ProbeOutcome::SameCapabilityRejection,
            now,
        );

        // Assert
        let window = reg.snapshot()[0].expires_at.duration_since(now);
        let base = decay * 2;
        let span = decay / JITTER_DIVISOR;
        assert!(
            window >= base.saturating_sub(span),
            "window {window:?} below floor"
        );
        assert!(window <= base + span, "window {window:?} above ceiling");
    }

    #[test]
    fn cap_eviction_removes_oldest_last_seen_and_warns() {
        // Arrange -- cap of 2, three distinct keys with rising last_seen.
        let reg =
            LearnedCapabilityRegistry::new(Duration::from_hours(1), Duration::from_mins(10), 2);
        let t0 = Instant::now();
        reg.observe(
            crate::learned_capability::LearnKey {
                state_key: "n",
                feature_key_raw: "cap_a",
                provider_kind: "openai-compat",
            },
            crate::learned_capability::NegativeEvidence {
                tier: SignalTier::SelfIdentifying,
                phase: FailurePhase::F1,
                source: EvidenceSource::Live,
                evidence_class: None,
            },
            t0,
        );
        reg.observe(
            crate::learned_capability::LearnKey {
                state_key: "n",
                feature_key_raw: "cap_b",
                provider_kind: "openai-compat",
            },
            crate::learned_capability::NegativeEvidence {
                tier: SignalTier::SelfIdentifying,
                phase: FailurePhase::F1,
                source: EvidenceSource::Live,
                evidence_class: None,
            },
            t0 + Duration::from_secs(1),
        );

        // Act -- the third insert forces eviction of the oldest (cap_a).
        let events = routectl_testkit::capture_events(|| {
            reg.observe(
                crate::learned_capability::LearnKey {
                    state_key: "n",
                    feature_key_raw: "cap_c",
                    provider_kind: "openai-compat",
                },
                crate::learned_capability::NegativeEvidence {
                    tier: SignalTier::SelfIdentifying,
                    phase: FailurePhase::F1,
                    source: EvidenceSource::Live,
                    evidence_class: None,
                },
                t0 + Duration::from_secs(2),
            );
        });

        // Assert
        let keys: Vec<String> = reg.snapshot().into_iter().map(|e| e.feature_key).collect();
        assert!(
            !keys.contains(&"cap_a".to_string()),
            "oldest entry must be evicted"
        );
        assert!(keys.contains(&"cap_b".to_string()));
        assert!(keys.contains(&"cap_c".to_string()));
        let warn = events
            .iter()
            .find(|e| e.level == tracing::Level::WARN)
            .expect("eviction must emit a WARN");
        assert_eq!(warn.field("event"), Some("evict"));
        assert_eq!(warn.field("capability_key"), Some("cap_a"));
        assert_eq!(warn.field("state_key"), Some("n"));
        assert_eq!(warn.field("max_entries"), Some("2"));
    }

    #[test]
    fn snapshot_exposes_contract_fields() {
        // Arrange
        let reg = registry();
        let t0 = Instant::now();
        reg.observe(
            crate::learned_capability::LearnKey {
                state_key: "nick",
                feature_key_raw: "web_search",
                provider_kind: "openai-compat",
            },
            crate::learned_capability::NegativeEvidence {
                tier: SignalTier::SelfIdentifying,
                phase: FailurePhase::F1,
                source: EvidenceSource::Live,
                evidence_class: None,
            },
            t0,
        );

        // Act
        let snap = reg.snapshot();

        // Assert
        assert_eq!(snap.len(), 1);
        let entry = &snap[0];
        assert_eq!(entry.state_key, "nick");
        assert_eq!(entry.feature_key, "web_search");
        assert_eq!(entry.signal_tier, SignalTier::SelfIdentifying);
        assert_eq!(entry.observations, 1);
        assert_eq!(entry.first_seen, t0);
        assert_eq!(entry.last_seen, t0);
        assert_eq!(entry.expires_at, t0 + DECAY);
        // The observe path mints an F1/Live negative.
        assert_eq!(entry.phase, FailurePhase::F1);
        assert_eq!(entry.source, EvidenceSource::Live);
    }

    #[test]
    fn snapshot_feature_key_is_normalized_for_bedrock() {
        // Arrange -- a raw Bedrock field path is normalized on insert.
        let reg = registry();
        let t0 = Instant::now();
        reg.observe(
            crate::learned_capability::LearnKey {
                state_key: "nick",
                feature_key_raw: "additionalModelRequestFields.anthropic_beta",
                provider_kind: "bedrock",
            },
            crate::learned_capability::NegativeEvidence {
                tier: SignalTier::SelfIdentifying,
                phase: FailurePhase::F1,
                source: EvidenceSource::Live,
                evidence_class: None,
            },
            t0,
        );

        // Act
        let snap = reg.snapshot();

        // Assert -- stored under the normalized key; both raw and
        // normalized lookups meet the insert.
        assert_eq!(snap[0].feature_key, "anthropic_beta");
        assert_eq!(
            reg.acting_negative_for("nick", "anthropic_beta", "bedrock", t0),
            RoutingDecision::RouteAway {
                signal: SignalTier::SelfIdentifying,
                phase: FailurePhase::F1,
            }
        );
        assert_eq!(
            reg.acting_negative_for(
                "nick",
                "additionalModelRequestFields.anthropic_beta",
                "bedrock",
                t0
            ),
            RoutingDecision::RouteAway {
                signal: SignalTier::SelfIdentifying,
                phase: FailurePhase::F1,
            }
        );
    }

    #[test]
    fn export_import_round_trips_all_entries() {
        // Arrange
        let reg = registry();
        let t0 = Instant::now();
        reg.observe(
            crate::learned_capability::LearnKey {
                state_key: "n1",
                feature_key_raw: "web_search",
                provider_kind: "openai-compat",
            },
            crate::learned_capability::NegativeEvidence {
                tier: SignalTier::SelfIdentifying,
                phase: FailurePhase::F1,
                source: EvidenceSource::Live,
                evidence_class: None,
            },
            t0,
        );
        reg.observe(
            crate::learned_capability::LearnKey {
                state_key: "n2",
                feature_key_raw: "computer_use",
                provider_kind: "anthropic-api",
            },
            crate::learned_capability::NegativeEvidence {
                tier: SignalTier::Inferred,
                phase: FailurePhase::F1,
                source: EvidenceSource::Live,
                evidence_class: None,
            },
            t0,
        );
        // A non-default (phase, source) pair proves both survive the
        // round-trip, not just the F1/Live the observe path mints.
        reg.import_entries(vec![ExportedEntry {
            provider_kind: "openai-compat".into(),
            state_key: "n3".into(),
            feature_key: "prefill".into(),
            verdict: EntryVerdict::Negative,
            signal: SignalTier::Inferred,
            observations: 2,
            first_seen: t0,
            last_seen: t0,
            expires_at: t0 + Duration::from_hours(1),
            evidence_class: None,
            phase: FailurePhase::F2,
            source: EvidenceSource::Probe,
            in_flight: false,
            consecutive_failed_probes: 0,
        }]);

        // Act
        let exported = reg.export_entries();
        let reg2 = registry();
        reg2.import_entries(exported);

        // Assert -- snapshots match once sorted for a stable comparison
        // (the derived `PartialEq` covers phase + source too).
        let mut a = reg.snapshot();
        let mut b = reg2.snapshot();
        a.sort_by(|x, y| x.feature_key.cmp(&y.feature_key));
        b.sort_by(|x, y| x.feature_key.cmp(&y.feature_key));
        assert_eq!(a, b);

        // The non-default attribution rode across intact.
        let n3 = b
            .iter()
            .find(|e| e.state_key == "n3")
            .expect("the imported entry survives the round-trip");
        assert_eq!(n3.phase, FailurePhase::F2);
        assert_eq!(n3.source, EvidenceSource::Probe);
    }

    #[test]
    fn imported_f2_negative_routes_away_carrying_its_phase() {
        // Arrange -- an acting F2 negative loaded via hot-reload carry-over.
        let reg = registry();
        let t0 = Instant::now();
        reg.import_entries(vec![ExportedEntry {
            provider_kind: "openai-compat".into(),
            state_key: "nick".into(),
            feature_key: "web_search".into(),
            verdict: EntryVerdict::Negative,
            signal: SignalTier::SelfIdentifying,
            observations: 1,
            first_seen: t0,
            last_seen: t0,
            expires_at: t0 + DECAY,
            evidence_class: None,
            phase: FailurePhase::F2,
            source: EvidenceSource::Live,
            in_flight: false,
            consecutive_failed_probes: 0,
        }]);

        // Act / Assert -- the route-away decision surfaces the F2 phase so
        // the strip site reads it directly, no second registry lookup.
        assert_eq!(
            reg.acting_negative_for("nick", "web_search", "openai-compat", t0),
            RoutingDecision::RouteAway {
                signal: SignalTier::SelfIdentifying,
                phase: FailurePhase::F2,
            }
        );
    }

    #[test]
    fn clear_all_empties_the_registry() {
        // Arrange
        let reg = registry();
        let t0 = Instant::now();
        reg.observe(
            crate::learned_capability::LearnKey {
                state_key: "n",
                feature_key_raw: "web_search",
                provider_kind: "openai-compat",
            },
            crate::learned_capability::NegativeEvidence {
                tier: SignalTier::SelfIdentifying,
                phase: FailurePhase::F1,
                source: EvidenceSource::Live,
                evidence_class: None,
            },
            t0,
        );
        assert!(!reg.is_empty());

        // Act
        reg.clear_all();

        // Assert
        assert!(reg.is_empty());
    }

    #[test]
    fn unknown_key_allows_routing() {
        // Arrange
        let reg = registry();
        let t0 = Instant::now();

        // Act / Assert -- nothing learned about this target/feature.
        assert_eq!(
            reg.acting_negative_for("absent", "web_search", "openai-compat", t0),
            RoutingDecision::Allow
        );
    }

    #[test]
    fn expire_keyed_lapses_entry_into_reprobe_without_touching_history() {
        // Arrange -- an acting self-identifying negative well inside decay.
        let reg = registry();
        let t0 = Instant::now();
        reg.observe(
            crate::learned_capability::LearnKey {
                state_key: "nick",
                feature_key_raw: "web_search",
                provider_kind: "openai-compat",
            },
            crate::learned_capability::NegativeEvidence {
                tier: SignalTier::SelfIdentifying,
                phase: FailurePhase::F1,
                source: EvidenceSource::Live,
                evidence_class: None,
            },
            t0,
        );
        assert_eq!(
            reg.acting_negative_for("nick", "web_search", "openai-compat", t0),
            RoutingDecision::RouteAway {
                signal: SignalTier::SelfIdentifying,
                phase: FailurePhase::F1,
            }
        );

        // Act -- keyed-expire at t0.
        let expired = reg.expire_keyed("nick", "web_search", "openai-compat", t0);

        // Assert -- the entry lapsed into a single re-probe, its observation
        // history left intact (only the decay clock reset).
        assert!(expired);
        assert_eq!(
            reg.acting_negative_for("nick", "web_search", "openai-compat", t0),
            RoutingDecision::ProbeAdmitted
        );
        let snap = reg.snapshot();
        assert_eq!(snap.len(), 1);
        assert_eq!(snap[0].observations, 1);
        assert_eq!(snap[0].first_seen, t0);
    }

    #[test]
    fn expire_keyed_absent_key_is_a_noop() {
        // Arrange
        let reg = registry();

        // Act / Assert -- nothing to expire for an unknown key.
        assert!(!reg.expire_keyed("nick", "web_search", "openai-compat", Instant::now()));
    }

    #[test]
    fn probe_admission_emits_expire_probe_event() {
        // Arrange -- an acting self-identifying negative past its decay window.
        let reg = registry();
        let t0 = Instant::now();
        reg.observe(
            crate::learned_capability::LearnKey {
                state_key: "nick",
                feature_key_raw: "web_search",
                provider_kind: "openai-compat",
            },
            crate::learned_capability::NegativeEvidence {
                tier: SignalTier::SelfIdentifying,
                phase: FailurePhase::F1,
                source: EvidenceSource::Live,
                evidence_class: None,
            },
            t0,
        );
        let expired = t0 + DECAY + Duration::from_secs(1);

        // Act -- the admission of the single re-probe emits the event.
        let events = routectl_testkit::capture_events(|| {
            assert_eq!(
                reg.acting_negative_for("nick", "web_search", "openai-compat", expired),
                RoutingDecision::ProbeAdmitted
            );
        });

        // Assert
        let ev = events
            .iter()
            .find(|e| e.field("event") == Some("expire_probe"))
            .expect("probe admission must emit an expire_probe event");
        assert_eq!(ev.field("state_key"), Some("nick"));
        assert_eq!(ev.field("capability_key"), Some("web_search"));
        assert_eq!(ev.field("signal_tier"), Some("self-identifying"));
    }

    #[test]
    fn successful_reprobe_emits_clear_event() {
        // Arrange -- an acting negative admitted for its single re-probe.
        let reg = registry();
        let t0 = Instant::now();
        reg.observe(
            crate::learned_capability::LearnKey {
                state_key: "nick",
                feature_key_raw: "web_search",
                provider_kind: "openai-compat",
            },
            crate::learned_capability::NegativeEvidence {
                tier: SignalTier::SelfIdentifying,
                phase: FailurePhase::F1,
                source: EvidenceSource::Live,
                evidence_class: None,
            },
            t0,
        );
        let expired = t0 + DECAY + Duration::from_secs(1);
        reg.acting_negative_for("nick", "web_search", "openai-compat", expired);

        // Act -- the probe succeeds; the entry is cleared with an event.
        let events = routectl_testkit::capture_events(|| {
            reg.record_probe_outcome(
                "nick",
                "web_search",
                "openai-compat",
                ProbeOutcome::Success,
                expired,
            );
        });

        // Assert -- fields captured from the removed entry.
        assert!(reg.is_empty());
        let ev = events
            .iter()
            .find(|e| e.field("event") == Some("clear"))
            .expect("successful re-probe must emit a clear event");
        assert_eq!(ev.field("state_key"), Some("nick"));
        assert_eq!(ev.field("capability_key"), Some("web_search"));
        assert_eq!(ev.field("signal_tier"), Some("self-identifying"));
    }

    // --- VerifiedWorking coexistence (verdict discriminator) ---

    #[test]
    fn observe_positive_acts_on_first_observation_and_routes_allow() {
        // Arrange
        let reg = registry();
        let t0 = Instant::now();

        // Act -- a single structural positive.
        let outcome = reg.observe_positive(
            "nick",
            "web_search",
            "openai-compat",
            EvidenceSource::Live,
            None,
            t0,
        );

        // Assert -- recorded, acting, but routes NOTHING (a positive never
        // routes away).
        assert_eq!(outcome, PositiveOutcome::Recorded);
        assert_eq!(
            reg.acting_negative_for("nick", "web_search", "openai-compat", t0),
            RoutingDecision::Allow
        );
        let snap = reg.snapshot();
        assert_eq!(snap.len(), 1);
        assert_eq!(snap[0].verdict, Verdict::VerifiedWorking);
        assert_eq!(snap[0].signal_tier, SignalTier::SelfIdentifying);
        assert_eq!(snap[0].observations, 1);
    }

    #[test]
    fn verified_positive_never_decays_or_claims_a_probe() {
        // Arrange -- a positive far past any plausible decay window.
        let reg = registry();
        let t0 = Instant::now();
        reg.observe_positive(
            "nick",
            "web_search",
            "openai-compat",
            EvidenceSource::Live,
            None,
            t0,
        );
        let long_after = t0 + DECAY * 100;

        // Act / Assert -- still Allow, never ProbeAdmitted: a positive is
        // excluded from is_expired and can never claim a re-probe slot.
        assert_eq!(
            reg.acting_negative_for("nick", "web_search", "openai-compat", long_after),
            RoutingDecision::Allow
        );
    }

    #[test]
    fn positive_outcome_separates_verdict_transitions_from_refreshes() {
        enum Prior {
            Empty,
            ResidentPositive,
            ResidentNegative,
            NegativeClearedByReprobe,
        }
        let rows = [
            ("fresh insert", Prior::Empty, PositiveOutcome::Recorded),
            (
                "same-verdict refresh",
                Prior::ResidentPositive,
                PositiveOutcome::Refreshed,
            ),
            (
                "resident negative",
                Prior::ResidentNegative,
                PositiveOutcome::SuppressedByNegative,
            ),
            (
                "positive replacing a re-probe-cleared negative",
                Prior::NegativeClearedByReprobe,
                PositiveOutcome::Recorded,
            ),
        ];
        for (name, prior, want) in rows {
            // Arrange
            let reg = registry();
            let t0 = Instant::now();
            let positive = |at| {
                reg.observe_positive(
                    "nick",
                    "web_search",
                    "openai-compat",
                    EvidenceSource::Live,
                    None,
                    at,
                )
            };
            let negative = || {
                reg.observe(
                    crate::learned_capability::LearnKey {
                        state_key: "nick",
                        feature_key_raw: "web_search",
                        provider_kind: "openai-compat",
                    },
                    crate::learned_capability::NegativeEvidence {
                        tier: SignalTier::SelfIdentifying,
                        phase: FailurePhase::F1,
                        source: EvidenceSource::Live,
                        evidence_class: None,
                    },
                    t0,
                )
            };
            let now = match prior {
                Prior::Empty => t0,
                Prior::ResidentPositive => {
                    positive(t0);
                    t0 + Duration::from_secs(1)
                }
                Prior::ResidentNegative => {
                    negative();
                    t0
                }
                Prior::NegativeClearedByReprobe => {
                    negative();
                    let expired = t0 + DECAY + Duration::from_secs(1);
                    reg.acting_negative_for("nick", "web_search", "openai-compat", expired);
                    reg.record_probe_outcome(
                        "nick",
                        "web_search",
                        "openai-compat",
                        ProbeOutcome::Success,
                        expired,
                    );
                    expired
                }
            };

            // Act
            let outcome = positive(now);

            // Assert
            assert_eq!(outcome, want, "{name}");
        }
    }

    #[test]
    fn same_verdict_refresh_advances_the_resident_positive() {
        // Arrange -- a resident VerifiedWorking positive.
        let reg = registry();
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_mins(1);
        let positive = |at| {
            reg.observe_positive(
                "nick",
                "web_search",
                "openai-compat",
                EvidenceSource::Live,
                None,
                at,
            )
        };
        positive(t0);

        // Act
        positive(t1);

        // Assert -- unpersisted, but the in-memory entry still records the
        // traffic, so eviction keeps preferring genuinely idle keys.
        let snap = reg.snapshot();
        assert_eq!(snap.len(), 1);
        assert_eq!(snap[0].verdict, Verdict::VerifiedWorking);
        assert_eq!(snap[0].observations, 2);
        assert_eq!(snap[0].first_seen, t0);
        assert_eq!(snap[0].last_seen, t1);
    }

    #[test]
    fn passive_positive_no_ops_on_resident_negative() {
        // Arrange -- an acting self-identifying negative resides.
        let reg = registry();
        let t0 = Instant::now();
        reg.observe(
            crate::learned_capability::LearnKey {
                state_key: "nick",
                feature_key_raw: "web_search",
                provider_kind: "openai-compat",
            },
            crate::learned_capability::NegativeEvidence {
                tier: SignalTier::SelfIdentifying,
                phase: FailurePhase::F1,
                source: EvidenceSource::Live,
                evidence_class: None,
            },
            t0,
        );

        // Act -- a passive positive must NOT clear the negative.
        let outcome = reg.observe_positive(
            "nick",
            "web_search",
            "openai-compat",
            EvidenceSource::Live,
            None,
            t0,
        );

        // Assert -- suppressed; the negative still routes away.
        assert_eq!(outcome, PositiveOutcome::SuppressedByNegative);
        assert_eq!(
            reg.acting_negative_for("nick", "web_search", "openai-compat", t0),
            RoutingDecision::RouteAway {
                signal: SignalTier::SelfIdentifying,
                phase: FailurePhase::F1,
            }
        );
        assert_eq!(
            reg.snapshot()[0].verdict,
            Verdict::LearnedBroken(FailurePhase::F1)
        );
    }

    #[test]
    fn fresh_self_identifying_negative_replaces_resident_verified() {
        // Arrange -- a resident VerifiedWorking positive.
        let reg = registry();
        let t0 = Instant::now();
        reg.observe_positive(
            "nick",
            "web_search",
            "openai-compat",
            EvidenceSource::Live,
            None,
            t0,
        );
        assert_eq!(reg.snapshot()[0].verdict, Verdict::VerifiedWorking);

        // Act -- a fresh self-identifying negative supersedes it.
        let outcome = reg.observe(
            crate::learned_capability::LearnKey {
                state_key: "nick",
                feature_key_raw: "web_search",
                provider_kind: "openai-compat",
            },
            crate::learned_capability::NegativeEvidence {
                tier: SignalTier::SelfIdentifying,
                phase: FailurePhase::F1,
                source: EvidenceSource::Live,
                evidence_class: None,
            },
            t0,
        );

        // Assert -- the positive is replaced by an acting negative.
        assert_eq!(outcome, Some(ObserveOutcome::Acting));
        let snap = reg.snapshot();
        assert_eq!(snap.len(), 1);
        assert_eq!(snap[0].verdict, Verdict::LearnedBroken(FailurePhase::F1));
        assert_eq!(
            reg.acting_negative_for("nick", "web_search", "openai-compat", t0),
            RoutingDecision::RouteAway {
                signal: SignalTier::SelfIdentifying,
                phase: FailurePhase::F1,
            }
        );
    }

    #[test]
    fn inferred_negative_does_not_replace_resident_verified() {
        // Arrange -- a resident VerifiedWorking positive.
        let reg = registry();
        let t0 = Instant::now();
        reg.observe_positive(
            "nick",
            "web_search",
            "openai-compat",
            EvidenceSource::Live,
            None,
            t0,
        );

        // Act -- a single INFERRED negative is sub-threshold evidence, weaker
        // than the structural positive: it must be dropped, leaving the
        // verified entry resident.
        let outcome = reg.observe(
            crate::learned_capability::LearnKey {
                state_key: "nick",
                feature_key_raw: "web_search",
                provider_kind: "openai-compat",
            },
            crate::learned_capability::NegativeEvidence {
                tier: SignalTier::Inferred,
                phase: FailurePhase::F3,
                source: EvidenceSource::Live,
                evidence_class: None,
            },
            t0,
        );

        // Assert -- no acting negative; the verified positive survives intact
        // and routing stays Allow.
        assert_eq!(outcome, Some(ObserveOutcome::Pending));
        let snap = reg.snapshot();
        assert_eq!(snap.len(), 1);
        assert_eq!(snap[0].verdict, Verdict::VerifiedWorking);
        assert_eq!(snap[0].observations, 1);
        assert_eq!(
            reg.acting_negative_for("nick", "web_search", "openai-compat", t0),
            RoutingDecision::Allow
        );

        // A later SELF-IDENTIFYING negative still replaces the survivor.
        let outcome = reg.observe(
            crate::learned_capability::LearnKey {
                state_key: "nick",
                feature_key_raw: "web_search",
                provider_kind: "openai-compat",
            },
            crate::learned_capability::NegativeEvidence {
                tier: SignalTier::SelfIdentifying,
                phase: FailurePhase::F1,
                source: EvidenceSource::Live,
                evidence_class: None,
            },
            t0,
        );
        assert_eq!(outcome, Some(ObserveOutcome::Acting));
        assert_eq!(
            reg.snapshot()[0].verdict,
            Verdict::LearnedBroken(FailurePhase::F1)
        );
    }

    #[test]
    fn f3_live_acting_negative_is_advisory_and_routes_allow() {
        // Arrange -- an F3 suspect-absence negative via the inferred window
        // reaching N=2 (the existing corroboration path, no new threshold).
        let reg = registry();
        let t0 = Instant::now();
        reg.observe(
            crate::learned_capability::LearnKey {
                state_key: "nick",
                feature_key_raw: "structured_output",
                provider_kind: "openai-compat",
            },
            crate::learned_capability::NegativeEvidence {
                tier: SignalTier::Inferred,
                phase: FailurePhase::F3,
                source: EvidenceSource::Live,
                evidence_class: None,
            },
            t0,
        );
        let confirm = t0 + WINDOW / 2;
        let outcome = reg.observe(
            crate::learned_capability::LearnKey {
                state_key: "nick",
                feature_key_raw: "structured_output",
                provider_kind: "openai-compat",
            },
            crate::learned_capability::NegativeEvidence {
                tier: SignalTier::Inferred,
                phase: FailurePhase::F3,
                source: EvidenceSource::Live,
                evidence_class: None,
            },
            confirm,
        );

        // Assert -- acting (N=2), but F3+Live routes NOTHING (advisory-only);
        // it stays visible in the snapshot for the status surface.
        assert_eq!(outcome, Some(ObserveOutcome::Acting));
        assert_eq!(
            reg.acting_negative_for("nick", "structured_output", "openai-compat", confirm),
            RoutingDecision::Allow
        );
        let snap = reg.snapshot();
        assert_eq!(snap[0].verdict, Verdict::LearnedBroken(FailurePhase::F3));
        assert_eq!(snap[0].phase, FailurePhase::F3);
        assert_eq!(snap[0].source, EvidenceSource::Live);
    }

    #[test]
    fn f3_probe_acting_negative_routes_away() {
        // Arrange -- the same F3 suspect-absence admission as the live case
        // (inferred window reaching N=2), differing ONLY in evidence source.
        // A probe-sourced F3 negative carries routing authority, so it routes
        // away where the live-sourced twin stays advisory.
        let reg = registry();
        let t0 = Instant::now();
        reg.observe(
            crate::learned_capability::LearnKey {
                state_key: "nick",
                feature_key_raw: "structured_output",
                provider_kind: "openai-compat",
            },
            crate::learned_capability::NegativeEvidence {
                tier: SignalTier::Inferred,
                phase: FailurePhase::F3,
                source: EvidenceSource::Probe,
                evidence_class: None,
            },
            t0,
        );
        let confirm = t0 + WINDOW / 2;
        let outcome = reg.observe(
            crate::learned_capability::LearnKey {
                state_key: "nick",
                feature_key_raw: "structured_output",
                provider_kind: "openai-compat",
            },
            crate::learned_capability::NegativeEvidence {
                tier: SignalTier::Inferred,
                phase: FailurePhase::F3,
                source: EvidenceSource::Probe,
                evidence_class: None,
            },
            confirm,
        );

        // Assert -- acting (N=2), and F3+Probe routes away (not advisory).
        assert_eq!(outcome, Some(ObserveOutcome::Acting));
        assert_eq!(
            reg.acting_negative_for("nick", "structured_output", "openai-compat", confirm),
            RoutingDecision::RouteAway {
                signal: SignalTier::Inferred,
                phase: FailurePhase::F3,
            }
        );
        let snap = reg.snapshot();
        assert_eq!(snap[0].source, EvidenceSource::Probe);
    }

    #[test]
    fn is_verified_working_reflects_resident_verdict() {
        // Arrange
        let reg = registry();
        let t0 = Instant::now();

        // Absent key: not verified.
        assert!(!reg.is_verified_working("nick", "web_search", "openai-compat", t0));

        // A positive: verified.
        reg.observe_positive(
            "nick",
            "web_search",
            "openai-compat",
            EvidenceSource::Live,
            None,
            t0,
        );
        assert!(reg.is_verified_working("nick", "web_search", "openai-compat", t0));

        // A negative on a different key: not verified.
        reg.observe(
            crate::learned_capability::LearnKey {
                state_key: "nick",
                feature_key_raw: "computer_use",
                provider_kind: "openai-compat",
            },
            crate::learned_capability::NegativeEvidence {
                tier: SignalTier::SelfIdentifying,
                phase: FailurePhase::F1,
                source: EvidenceSource::Live,
                evidence_class: None,
            },
            t0,
        );
        assert!(!reg.is_verified_working("nick", "computer_use", "openai-compat", t0));
    }

    #[test]
    fn export_import_round_trips_the_verified_discriminator() {
        // Arrange -- a positive and a negative coexisting on distinct keys.
        let reg = registry();
        let t0 = Instant::now();
        reg.observe_positive(
            "np",
            "web_search",
            "openai-compat",
            EvidenceSource::Live,
            None,
            t0,
        );
        reg.observe(
            crate::learned_capability::LearnKey {
                state_key: "nn",
                feature_key_raw: "computer_use",
                provider_kind: "openai-compat",
            },
            crate::learned_capability::NegativeEvidence {
                tier: SignalTier::SelfIdentifying,
                phase: FailurePhase::F2,
                source: EvidenceSource::Live,
                evidence_class: None,
            },
            t0,
        );

        // Act -- round-trip through export / import.
        let reg2 = registry();
        reg2.import_entries(reg.export_entries());

        // Assert -- the discriminator survives on both sides.
        let verdict_of = |snap: &[LearnedRegistryEntry], sk: &str| {
            snap.iter().find(|e| e.state_key == sk).unwrap().verdict
        };
        let snap = reg2.snapshot();
        assert_eq!(verdict_of(&snap, "np"), Verdict::VerifiedWorking);
        assert_eq!(
            verdict_of(&snap, "nn"),
            Verdict::LearnedBroken(FailurePhase::F2)
        );
    }

    #[test]
    fn admission_is_deterministic_over_same_observations_and_now() {
        // Stage-two admission purity: the same observation sequence replayed with the
        // same `now` timestamps yields an identical registry state. Admission
        // consults only its arguments plus `now` -- no internal clock -- so a
        // shared `t0` drives both replays to a byte-identical snapshot.
        let t0 = Instant::now();
        let apply = |t0: Instant| {
            let reg = registry();
            reg.observe_positive(
                "np",
                "web_search",
                "openai-compat",
                EvidenceSource::Live,
                None,
                t0,
            );
            reg.observe(
                crate::learned_capability::LearnKey {
                    state_key: "nn",
                    feature_key_raw: "structured_output",
                    provider_kind: "openai-compat",
                },
                crate::learned_capability::NegativeEvidence {
                    tier: SignalTier::Inferred,
                    phase: FailurePhase::F3,
                    source: EvidenceSource::Live,
                    evidence_class: None,
                },
                t0,
            );
            reg.observe(
                crate::learned_capability::LearnKey {
                    state_key: "nn",
                    feature_key_raw: "structured_output",
                    provider_kind: "openai-compat",
                },
                crate::learned_capability::NegativeEvidence {
                    tier: SignalTier::Inferred,
                    phase: FailurePhase::F3,
                    source: EvidenceSource::Live,
                    evidence_class: None,
                },
                t0 + WINDOW / 2,
            );
            reg.observe(
                crate::learned_capability::LearnKey {
                    state_key: "ns",
                    feature_key_raw: "computer_use",
                    provider_kind: "openai-compat",
                },
                crate::learned_capability::NegativeEvidence {
                    tier: SignalTier::SelfIdentifying,
                    phase: FailurePhase::F1,
                    source: EvidenceSource::Live,
                    evidence_class: None,
                },
                t0,
            );
            let mut snap = reg.snapshot();
            snap.sort_by(|a, b| {
                (a.state_key.clone(), a.feature_key.clone())
                    .cmp(&(b.state_key.clone(), b.feature_key.clone()))
            });
            snap
        };

        // Identical timestamps -> identical entry state, field-for-field
        // (the derived `PartialEq` covers verdict, tier, phase, source, and
        // the monotonic instants alike).
        assert_eq!(apply(t0), apply(t0));
    }
}

#[cfg(test)]
#[path = "learned_capability_authority_tests.rs"]
mod authority_tests;

#[cfg(test)]
#[path = "learned_capability_generation_tests.rs"]
mod generation_tests;

#[cfg(test)]
#[path = "learned_capability_purge_tests.rs"]
mod purge_tests;

#[cfg(test)]
#[path = "learned_capability_owner_tests.rs"]
mod owner_tests;

#[cfg(test)]
#[path = "learned_capability_namespace_tests.rs"]
mod namespace_tests;

#[cfg(test)]
#[path = "learned_capability_beta_cap_tests.rs"]
mod beta_cap_tests;

#[cfg(test)]
#[path = "learned_capability_admission_tests.rs"]
mod admission_tests;

#[cfg(test)]
#[path = "learned_capability_seed_clear_tests.rs"]
mod seed_clear_tests;

#[cfg(test)]
#[path = "learned_capability_field_table_tests.rs"]
mod field_table_tests;
