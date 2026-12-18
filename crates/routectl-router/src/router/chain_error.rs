//! The error a fallback walk returns when no attempt committed.
//!
//! Every failure the walk records is ranked by its [`FailureClass`]: an error
//! that names the request itself outranks one a later target produced only
//! because the walk fell back to it. Highest tier first:
//!
//! 1. `ContextWindow`
//! 2. `BadRequest`, `ContentPolicy`
//! 3. every other class (`FeatureUnsupported`, `Auth`, `RateLimited`,
//!    `Overloaded`, `ServerError`, `NetworkError`, `Timeout`, `Unknown`)
//!
//! A higher tier wins; on an equal tier the later error wins, so a walk whose
//! failures share one tier returns its last error. A refusal raised before
//! dialing a target depends on that target, so it ranks in the lowest tier
//! whatever its class: the router's own (an unknown provider, a pairing or a
//! stripped capability the target cannot carry) and a provider's refusal to
//! build the request for its wire (any error carrying a refusal reason, which
//! providers raise only while preparing the request). A local gate refusal
//! (`LocallyUnavailable`) is held apart and returned only when the walk
//! recorded nothing else.

use routectl_core::Error;
use routectl_core::failure_class::{FailureClass, classify};

use super::class_observe::{class_label, upstream_facts};
use super::credential_park::merge_gate_refusal;

/// Tier of an exceeded context window: it is wrong on every target that
/// shares the model.
const CONTEXT_WINDOW_TIER: u8 = 3;
/// Tier of a request the upstream refused as invalid or disallowed.
const REQUEST_FAULT_TIER: u8 = 2;
/// Tier of every failure that depends on the target that answered it.
const TARGET_TIER: u8 = 1;

/// How much `class` says about the request rather than the target that
/// answered it; higher outranks lower.
///
/// [`FailureClass`] is `#[non_exhaustive]`, so the compiler demands a
/// catch-all. Every class core defines today is named above it; the catch-all
/// ranks a class added later at the lowest tier, so an unaudited class never
/// masks a ranked one. A new class is tiered here explicitly.
pub(super) const fn rank_failure(class: &FailureClass) -> u8 {
    match class {
        FailureClass::ContextWindow => CONTEXT_WINDOW_TIER,
        FailureClass::BadRequest | FailureClass::ContentPolicy => REQUEST_FAULT_TIER,
        FailureClass::FeatureUnsupported { .. }
        | FailureClass::Auth
        | FailureClass::RateLimited
        | FailureClass::Overloaded
        | FailureClass::ServerError
        | FailureClass::NetworkError
        | FailureClass::Timeout
        | FailureClass::Unknown => TARGET_TIER,
        _ => TARGET_TIER,
    }
}

/// The tier `err`, classified as `class`, ranks in. A refusal to build the
/// request for this target was raised before it was dialed.
const fn tier_of(err: &Error, class: &FailureClass) -> u8 {
    if err.refusal_reason().is_some() {
        TARGET_TIER
    } else {
        rank_failure(class)
    }
}

/// One recorded error, its tier and its class label.
struct Ranked {
    err: Error,
    tier: u8,
    class: &'static str,
}

impl Ranked {
    const fn classified(err: Error, class: &FailureClass) -> Self {
        Self {
            tier: tier_of(&err, class),
            err,
            class: class_label(class),
        }
    }
}

/// The walk's running choice of the error it returns on exhaustion.
#[derive(Default)]
pub(super) struct ChainError {
    /// The highest-ranked error recorded so far.
    chosen: Option<Ranked>,
    /// An error held across a same-target re-dispatch (an auth refresh or a
    /// learner repair). The re-dispatch's own failure replaces it outright:
    /// the recovery already acted on it. It is ranked only if the walk leaves
    /// the target without another failure, for instance on a gate refusal.
    pending: Option<Ranked>,
    /// The local gate refusals, folded into one.
    refusal: Option<Error>,
}

/// What the walk returns after recording a candidate, in closed tokens.
pub(super) struct Returned {
    /// The class label of the returned error.
    pub(super) class: &'static str,
    /// The upstream status of the returned error, if it has one.
    pub(super) status: Option<u16>,
    /// Whether the returned error is the candidate itself.
    pub(super) is_candidate: bool,
}

impl ChainError {
    /// Record a failure classified as `class`. It supersedes any error held
    /// across this target's re-dispatch.
    pub(super) fn record(&mut self, err: Error, class: &FailureClass) {
        self.pending = None;
        self.rank_in(Ranked::classified(err, class));
    }

    /// Record a refusal raised before `err`'s target was dialed; it ranks in
    /// the lowest tier.
    pub(super) fn record_local(&mut self, err: Error) {
        let class = class_label(&classify(&err, None).class);
        self.pending = None;
        self.rank_in(Ranked {
            err,
            tier: TARGET_TIER,
            class,
        });
    }

    /// Hold `err` across a same-target re-dispatch; see `pending`.
    pub(super) fn hold_recovered(&mut self, err: Error, class: &FailureClass) {
        self.pending = Some(Ranked::classified(err, class));
    }

    /// Fold a local gate refusal. It never displaces a recorded error.
    pub(super) fn merge_refusal(&mut self, refusal: Error) {
        merge_gate_refusal(&mut self.refusal, refusal);
    }

    /// Rank a held error the walk left its target without superseding.
    pub(super) fn settle(&mut self) {
        if let Some(pending) = self.pending.take() {
            self.rank_in(pending);
        }
    }

    /// What the walk would return were `err`, classified as `class`, recorded
    /// now.
    pub(super) fn returned_after(&self, err: &Error, class: &FailureClass) -> Returned {
        match self.chosen.as_ref() {
            Some(chosen) if !self.takes(tier_of(err, class)) => Returned {
                class: chosen.class,
                status: upstream_facts(&chosen.err).status,
                is_candidate: false,
            },
            _ => Returned {
                class: class_label(class),
                status: upstream_facts(err).status,
                is_candidate: true,
            },
        }
    }

    /// The error the exhausted walk returns, if it recorded any.
    pub(super) fn into_error(mut self) -> Option<Error> {
        self.settle();
        self.chosen.map(|chosen| chosen.err).or(self.refusal)
    }

    fn takes(&self, tier: u8) -> bool {
        self.chosen
            .as_ref()
            .is_none_or(|chosen| tier >= chosen.tier)
    }

    fn rank_in(&mut self, candidate: Ranked) {
        if self.takes(candidate.tier) {
            self.chosen = Some(candidate);
        }
    }
}

#[cfg(test)]
#[path = "chain_error_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "chain_error_walk_tests.rs"]
mod walk_tests;
