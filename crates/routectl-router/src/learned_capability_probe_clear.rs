//! The field-verdict operations a re-check probe settles through: the stamp a
//! probe captures before it dials, the admission that decides a clear at the
//! moment its `cleared` row is handed to the writer, the removal that retires
//! exactly that version once the row is durable, and the in-place refresh a
//! re-confirming rejection applies.
//!
//! All of them are keyed by the minted [`FieldVerdictKey`], never a free-form
//! string, and all of them run under the guarded READ primitive: none produces
//! a new version of the key's state. The removal retires the version the
//! durable clear names, as `finalize_purge` does, and the refresh extends the
//! decay of the version already resident. Minting an incarnation for either
//! would restamp a surviving row and orphan the canary state its pre-flight
//! eligibility is keyed on.
//!
//! # Where a clear is decided
//!
//! The clear is TEACHING and is checked against the probe's learning
//! admission, in the same guard that hands the row to the writer. A disable
//! publication closes the lifetime under that guard's write side, so a clear
//! is either queued before the disable lands or refused after it, never
//! half of each. Once queued it is a write accepted before the disable: the
//! removal that follows its durable acknowledgement is drain, matched on the
//! incarnation the row names and exempt from the lifetime, so memory and the
//! ledger end in the same state. The refresh hands its row over under the same
//! guard and waits for nothing: refused outright once the lifetime is closed,
//! it then writes no row either.

use std::time::Instant;

use routectl_core::capability::{FailurePhase, SignalTier};

use super::{
    GenerationOutcome, Intent, LearnedCapabilityRegistry, LearningAdmission, LearningClosed,
    NegativeState,
};
use crate::field_verdict::FieldVerdictKey;

/// One resident field negative's version, read under one guarded acquisition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FieldVerdictStamp {
    /// The resident entry's own incarnation.
    pub incarnation: u64,
    /// The effective persistence generation at the read, which an event
    /// describing this version is stamped with.
    pub persistence_generation: u64,
}

/// What a re-check finds resident for its identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldVerdictPresence {
    /// An acting or lapsed negative is resident at this stamp.
    Resident(FieldVerdictStamp),
    /// No negative is resident.
    Absent,
    /// The key cannot be read right now: a purge holds its lease, or the
    /// generation may not read it. Neither resident nor absent is known.
    Unreadable,
}

impl FieldVerdictPresence {
    /// The resident stamp, if any.
    #[must_use]
    pub const fn stamp(self) -> Option<FieldVerdictStamp> {
        match self {
            Self::Resident(stamp) => Some(stamp),
            Self::Absent | Self::Unreadable => None,
        }
    }
}

impl LearnedCapabilityRegistry {
    /// What negative is resident for `key`, read as `generation`.
    pub fn field_verdict_presence_in_generation(
        &self,
        generation: u64,
        key: &FieldVerdictKey,
        now: Instant,
    ) -> FieldVerdictPresence {
        let outcome = self.guarded_read(
            generation,
            key.registry_key(),
            key.capability_key(),
            key.provider_kind(),
            |entries, _leased| {
                let registry_key = Self::make_key(
                    key.registry_key(),
                    key.capability_key(),
                    key.provider_kind(),
                );
                Self::negative_state_in(self.field_repair_table(), entries, &registry_key, now)
                    != NegativeState::Absent
            },
        );
        match outcome {
            GenerationOutcome::Applied {
                value: true,
                incarnation,
                generation,
            } => FieldVerdictPresence::Resident(FieldVerdictStamp {
                incarnation,
                persistence_generation: generation,
            }),
            GenerationOutcome::Applied { value: false, .. } => FieldVerdictPresence::Absent,
            GenerationOutcome::Stale
            | GenerationOutcome::Reserved
            | GenerationOutcome::Exhausted
            | GenerationOutcome::FieldNamespace => FieldVerdictPresence::Unreadable,
        }
    }

    /// Decide a clear of `key`'s negative at `incarnation` under `admission`,
    /// handing its row to the writer through `admit` in the same guard.
    ///
    /// Refused with [`LearningClosed`] before anything is read when the
    /// admission's learning lifetime is closed. Otherwise reports what is
    /// resident, and runs `admit` only when a negative is resident at exactly
    /// `incarnation`. `admit` runs with the registry guard held, so it must be
    /// synchronous and must not re-enter this registry; its `None` means the
    /// writer did not take the row. The second value is `Some` only when the
    /// writer took it.
    pub(crate) fn admit_field_verdict_clear<T>(
        &self,
        admission: LearningAdmission,
        key: &FieldVerdictKey,
        incarnation: u64,
        now: Instant,
        admit: impl FnOnce() -> Option<T>,
    ) -> Result<(FieldVerdictPresence, Option<T>), LearningClosed> {
        let registry_key = Self::make_key(
            key.registry_key(),
            key.capability_key(),
            key.provider_kind(),
        );
        let outcome = self.guarded_keyed_checked(
            admission.generation(),
            Some(admission.lifetime()),
            Some(&registry_key),
            Intent::Read,
            key.capability_key(),
            |entries, _leased| {
                if Self::negative_state_in(self.field_repair_table(), entries, &registry_key, now)
                    == NegativeState::Absent
                {
                    return (false, None);
                }
                let at_incarnation = entries
                    .get(&registry_key)
                    .is_some_and(|entry| entry.incarnation == incarnation);
                (true, at_incarnation.then(admit).flatten())
            },
        )?;
        Ok(match outcome {
            GenerationOutcome::Applied {
                value: (true, admitted),
                incarnation,
                generation,
            } => (
                FieldVerdictPresence::Resident(FieldVerdictStamp {
                    incarnation,
                    persistence_generation: generation,
                }),
                admitted,
            ),
            GenerationOutcome::Applied {
                value: (false, _), ..
            } => (FieldVerdictPresence::Absent, None),
            GenerationOutcome::Stale
            | GenerationOutcome::Reserved
            | GenerationOutcome::Exhausted
            | GenerationOutcome::FieldNamespace => (FieldVerdictPresence::Unreadable, None),
        })
    }

    /// Remove `key`'s resident entry only while it is still at `incarnation`.
    /// Returns whether a row was removed.
    ///
    /// For a caller whose durable `cleared` row names `incarnation`: a row at
    /// any other incarnation is a lifecycle that clear has no evidence about.
    ///
    /// Not checked against a learning lifetime. A clear is decided when its
    /// row is admitted to the writer (`admit_field_verdict_clear`);
    /// this removal is what that accepted write drains to, and refusing it
    /// after the row landed would leave memory acting on a negative the
    /// ledger already retracted.
    pub fn remove_field_verdict_at_incarnation(
        &self,
        generation: u64,
        key: &FieldVerdictKey,
        incarnation: u64,
    ) -> bool {
        let outcome = self.guarded_read(
            generation,
            key.registry_key(),
            key.capability_key(),
            key.provider_kind(),
            |entries, _leased| {
                let registry_key = Self::make_key(
                    key.registry_key(),
                    key.capability_key(),
                    key.provider_kind(),
                );
                if entries
                    .get(&registry_key)
                    .is_some_and(|entry| entry.incarnation == incarnation)
                {
                    entries.remove(&registry_key).is_some()
                } else {
                    false
                }
            },
        );
        matches!(outcome, GenerationOutcome::Applied { value: true, .. })
    }

    /// Re-observe `key`'s resident negative at `tier`, only while it is still
    /// at `incarnation` and negative. Returns whether it was refreshed.
    ///
    /// Never creates a row: a refresh re-confirms the version a probe asked
    /// about, so an absent or replaced entry is left exactly as it is.
    ///
    /// Does not check a learning lifetime; production refreshes through
    /// `refresh_field_verdict_admitted`.
    pub fn refresh_field_verdict_at_incarnation(
        &self,
        generation: u64,
        key: &FieldVerdictKey,
        incarnation: u64,
        tier: SignalTier,
        now: Instant,
    ) -> bool {
        self.refresh_field_verdict_checked(generation, None, key, incarnation, tier, now, |_| ())
            .unwrap_or(false)
    }

    /// [`Self::refresh_field_verdict_at_incarnation`] under a learning
    /// admission: refused with [`LearningClosed`], touching nothing, once a
    /// disable publication closed the admission's lifetime.
    ///
    /// `admit` hands the refreshed negative's row to the writer, given the
    /// phase it was learned in. It runs only when a negative was refreshed and
    /// with the registry guard held, on the terms of
    /// [`Self::admit_field_verdict_clear`]: synchronous, never re-entering
    /// this registry.
    pub(crate) fn refresh_field_verdict_admitted(
        &self,
        admission: LearningAdmission,
        key: &FieldVerdictKey,
        incarnation: u64,
        tier: SignalTier,
        now: Instant,
        admit: impl FnOnce(FailurePhase),
    ) -> Result<bool, LearningClosed> {
        self.refresh_field_verdict_checked(
            admission.generation(),
            Some(admission.lifetime()),
            key,
            incarnation,
            tier,
            now,
            admit,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn refresh_field_verdict_checked(
        &self,
        generation: u64,
        lifetime: Option<u64>,
        key: &FieldVerdictKey,
        incarnation: u64,
        tier: SignalTier,
        now: Instant,
        admit: impl FnOnce(FailurePhase),
    ) -> Result<bool, LearningClosed> {
        let registry_key = Self::make_key(
            key.registry_key(),
            key.capability_key(),
            key.provider_kind(),
        );
        let outcome = self.guarded_keyed_checked(
            generation,
            lifetime,
            Some(&registry_key),
            Intent::Read,
            key.capability_key(),
            |entries, _leased| {
                if Self::negative_state_in(self.field_repair_table(), entries, &registry_key, now)
                    == NegativeState::Absent
                {
                    return false;
                }
                match entries.get_mut(&registry_key) {
                    Some(entry) if entry.incarnation == incarnation => {
                        self.observe_existing(entry, tier, now);
                        admit(entry.phase);
                        true
                    }
                    _ => false,
                }
            },
        )?;
        Ok(matches!(
            outcome,
            GenerationOutcome::Applied { value: true, .. }
        ))
    }
}
