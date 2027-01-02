//! The error a fallback walk returns when no attempt committed.
//!
//! Every failure the walk records is ranked by its [`FailureClass`]: an error
//! that names the request itself outranks one a later target produced only
//! because the walk fell back to it. Highest tier first:
//!
//! 1. `ContextWindow`
//! 2. `BadRequest`, `ContentPolicy`
//! 3. every other class (`FeatureUnsupported`, `Auth`, `RateLimited`,
//!    `Overloaded`, `ServerError`, `NetworkError`, `Timeout`,
//!    `RefusedReply`, `Unknown`)
//! 4. an upstream's refusal of the target's model for the account that asked,
//!    or its answer that it cannot count tokens
//! 5. a refusal raised before dialing a target, whatever its class
//!
//! A higher tier wins; on an equal tier the later error wins, so a walk whose
//! failures share one tier returns its last error. Tier 4 is a `BadRequest` by
//! class, but it says nothing about the request on another account, so it
//! never hides what another target answered. Tier 5 holds the router's
//! own refusals (an unknown provider, a pairing or a stripped capability the
//! target cannot carry, a client credential the request lacks) and a
//! provider's refusal to build the request for its wire (any error carrying a
//! refusal reason, which providers raise only while preparing the request), so
//! none of them replaces an error from a target that was dialed. A local gate
//! refusal (`LocallyUnavailable`) is held apart and returned only when the
//! walk recorded nothing else, except that one holding the refusal of a login
//! that was dialed (its 401 asked for a refresh and the refresh token was
//! refused) also outranks every tier below 3.

use routectl_core::failure_class::{FailureClass, classify};
use routectl_core::{Error, RefusalReason};

use super::class_observe::{class_label, upstream_facts};
use super::credential_park::merge_gate_refusal;
use super::dispatch_loop::HeldRateLimits;

/// Tier of an exceeded context window: it is wrong on every target that
/// shares the model.
const CONTEXT_WINDOW_TIER: u8 = 4;
/// Tier of a request the upstream refused as invalid or disallowed.
const REQUEST_FAULT_TIER: u8 = 3;
/// Tier of every failure that depends on the target that answered it.
const TARGET_TIER: u8 = 2;
/// Tier of a model refused for the one account that asked, and of a target
/// that cannot count tokens: neither says anything about another target.
const ACCOUNT_REFUSAL_TIER: u8 = 1;
/// Tier of a refusal raised before its target was dialed.
const REFUSAL_TIER: u8 = 0;
/// The name of the one refusal that carries no [`RefusalReason`].
const UNKNOWN_PROVIDER: &str = "unknown-provider";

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
        | FailureClass::RefusedReply
        | FailureClass::Unknown => TARGET_TIER,
        _ => TARGET_TIER,
    }
}

/// The stable name of the refusal `err` is, or `None` when its target was
/// dialed.
pub(super) fn refusal_name(err: &Error) -> Option<&'static str> {
    match err {
        Error::UnknownProvider(_) => Some(UNKNOWN_PROVIDER),
        _ => err.refusal_reason().map(RefusalReason::as_str),
    }
}

/// What the walk knows about an error it records.
#[derive(Clone, Copy)]
pub(super) struct Verdict<'a> {
    pub(super) class: &'a FailureClass,
    /// The upstream refused the target's model for the account that asked.
    pub(super) account_refused_model: bool,
}

impl<'a> From<&'a FailureClass> for Verdict<'a> {
    fn from(class: &'a FailureClass) -> Self {
        Self {
            class,
            account_refused_model: false,
        }
    }
}

/// The tier `err`, of which the walk knows `verdict`, ranks in.
fn tier_of(err: &Error, verdict: Verdict<'_>) -> u8 {
    if refusal_name(err).is_some() {
        REFUSAL_TIER
    } else if verdict.account_refused_model {
        ACCOUNT_REFUSAL_TIER
    } else {
        rank_failure(verdict.class)
    }
}

/// One recorded error, its tier and its class label.
struct Ranked {
    err: Error,
    tier: u8,
    class: &'static str,
}

impl Ranked {
    fn classified(err: Error, verdict: Verdict<'_>) -> Self {
        Self {
            tier: tier_of(&err, verdict),
            err,
            class: class_label(verdict.class),
        }
    }
}

/// The walk's running choice of the error it returns on exhaustion.
#[derive(Default)]
pub(super) struct ChainError {
    /// The highest-ranked error recorded so far.
    chosen: Option<Ranked>,
    /// An error held across a same-target re-dispatch (an auth refresh or a
    /// learner repair). The re-dispatch's own answer replaces it outright:
    /// the recovery already acted on it. It is ranked when the re-dispatch
    /// recorded no error of its own: a refusal, or a gate refusal.
    pending: Option<Ranked>,
    /// The name of the last refusal recorded.
    last_refusal: Option<&'static str>,
    /// The last 501 a token count walked past. It is ranked only once a
    /// refusal follows it: a count that ends on such answers alone reports
    /// that no target can count.
    incapable: Option<Ranked>,
    /// The local gate refusals, folded into one.
    gate_refusal: Option<Error>,
    /// Whether `gate_refusal` holds the refusal of a login that was dialed.
    dialed_login: bool,
    /// The 429s of the walk, logged once its end is known.
    pub(super) rate_limits: HeldRateLimits,
}

/// What the walk returns after recording a candidate, in closed tokens.
pub(super) struct Returned {
    /// The class label of the returned error.
    pub(super) class: &'static str,
    /// The upstream status of the returned error, if it has one.
    pub(super) status: Option<u16>,
    /// Whether the returned error is the candidate itself.
    pub(super) is_candidate: bool,
    /// The name of the last refusal the walk met, the candidate included.
    pub(super) refusal: Option<&'static str>,
}

impl ChainError {
    /// Record a failure under its `verdict`. One from a dialed target
    /// supersedes any error held across this target's re-dispatch; a refusal
    /// leaves the held error to be ranked.
    pub(super) fn record<'a>(&mut self, err: Error, verdict: impl Into<Verdict<'a>>) {
        if let Some(name) = refusal_name(&err) {
            self.last_refusal = Some(name);
            self.settle();
        } else {
            self.pending = None;
        }
        self.rank_in(Ranked::classified(err, verdict.into()));
    }

    /// Record a refusal raised before dialing a target, unclassified, and say
    /// what the walk would return now.
    pub(super) fn record_local(&mut self, err: Error) -> Returned {
        self.rank_incapable();
        let class = classify(&err, None).class;
        let returned = self.returned_after(&err, &class);
        self.record(err, &class);
        returned
    }

    /// Hold `err` across a same-target re-dispatch; see `pending`.
    pub(super) fn hold_recovered<'a>(&mut self, err: Error, verdict: impl Into<Verdict<'a>>) {
        self.pending = Some(Ranked::classified(err, verdict.into()));
    }

    /// Note that a token count's target answered `err`, that it cannot count.
    /// Only a dialed target's answer supersedes the error held across its
    /// re-dispatch.
    pub(super) fn note_incapable(&mut self, err: Error, class: &FailureClass) {
        if matches!(err, Error::Upstream { .. }) {
            self.pending = None;
            self.incapable = Some(Ranked {
                err,
                tier: ACCOUNT_REFUSAL_TIER,
                class: class_label(class),
            });
        }
    }

    fn rank_incapable(&mut self) {
        if let Some(incapable) = self.incapable.take() {
            self.rank_in(incapable);
        }
    }

    /// Fold a local gate refusal. It never displaces a recorded error.
    pub(super) fn merge_refusal(&mut self, refusal: Error) {
        self.rank_incapable();
        merge_gate_refusal(&mut self.gate_refusal, refusal);
    }

    /// The error of a walk a local gate `refusal` ends: a dialed target's, if
    /// any, else `refusal` itself, whatever other refusals were folded.
    pub(super) fn end_on_gate_refusal(mut self, refusal: Error) -> Error {
        if !self.dialed_login {
            self.gate_refusal = None;
        }
        self.merge_refusal(refusal);
        self.into_error().expect("the refusal was just folded")
    }

    /// Fold the refusal of a login that was dialed and can no longer be
    /// refreshed. It folds like a gate refusal, but neither a refusal raised
    /// before dialing nor a model refused for one account displaces the fold
    /// any more.
    pub(super) fn merge_dialed_login(&mut self, refusal: Error) {
        self.dialed_login = true;
        self.merge_refusal(refusal);
    }

    /// Whether the folded gate refusal is returned over an error of `tier`.
    const fn dialed_login_outranks(&self, tier: u8) -> bool {
        self.dialed_login && tier < TARGET_TIER
    }

    /// Rank a held error the walk left its target without superseding.
    pub(super) fn settle(&mut self) {
        if let Some(pending) = self.pending.take() {
            self.rank_in(pending);
        }
    }

    /// What the walk would return were `err` recorded under `verdict` now.
    pub(super) fn returned_after<'a>(
        &self,
        err: &Error,
        verdict: impl Into<Verdict<'a>>,
    ) -> Returned {
        let verdict = verdict.into();
        let refused = refusal_name(err);
        let held = self.pending.as_ref().filter(|_| refused.is_some());
        let standing = match (self.chosen.as_ref(), held) {
            (Some(chosen), Some(held)) if held.tier < chosen.tier => Some(chosen),
            (chosen, held) => held.or(chosen),
        };
        let refusal = refused.or(self.last_refusal);
        let tier = tier_of(err, verdict);
        let highest = standing.map_or(tier, |standing| standing.tier.max(tier));
        if self.dialed_login_outranks(highest) {
            return Returned {
                class: class_label(&FailureClass::Auth),
                status: None,
                is_candidate: false,
                refusal,
            };
        }
        match standing {
            Some(standing) if tier < standing.tier => Returned {
                class: standing.class,
                status: upstream_facts(&standing.err).status,
                is_candidate: false,
                refusal,
            },
            _ => Returned {
                class: class_label(verdict.class),
                status: upstream_facts(err).status,
                is_candidate: true,
                refusal,
            },
        }
    }

    /// The error the exhausted walk returns, if it recorded any.
    pub(super) fn into_error(mut self) -> Option<Error> {
        self.settle();
        let outranked = self
            .chosen
            .as_ref()
            .is_some_and(|chosen| self.dialed_login_outranks(chosen.tier));
        if outranked {
            return self.gate_refusal;
        }
        self.chosen.map(|chosen| chosen.err).or(self.gate_refusal)
    }

    fn rank_in(&mut self, candidate: Ranked) {
        let takes = self
            .chosen
            .as_ref()
            .is_none_or(|chosen| candidate.tier >= chosen.tier);
        if takes {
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

#[cfg(test)]
#[path = "chain_error_exit_tests.rs"]
mod exit_tests;

#[cfg(test)]
#[path = "chain_error_login_tests.rs"]
mod login_tests;

#[cfg(test)]
#[path = "chain_error_renewal_tests.rs"]
mod renewal_tests;

#[cfg(test)]
#[path = "chain_error_count_tests.rs"]
mod count_tests;
