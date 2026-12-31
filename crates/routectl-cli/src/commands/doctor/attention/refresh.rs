//! A login whose token refresh fails: the words for each reason, what to do
//! about it, and where a credential mark leaves the explaining to it.

use routectl_auth::{RenewalFailureReason, UnreadableLogins};
use routectl_router::runtime_state::UnusableCause;

use super::super::served::SeatFix;
use super::CredentialState;
use crate::commands::rerun::backtick_quotable;

#[cfg(test)]
#[path = "refresh_tests.rs"]
mod tests;

/// One login's current run of failed token refreshes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RefreshFailure {
    /// When the run began, in epoch ms.
    pub since_ms: i64,
    /// Why the latest refresh failed.
    pub reason: RenewalFailureReason,
    /// Whether something in the daemon refreshes the login again without the
    /// operator: a request, or the background check.
    pub is_retried: bool,
}

/// What the operator does about a credential. At most one is set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Remedy {
    /// The bare command that fixes it, copyable as is.
    pub fix: Option<String>,
    /// What fixes it in plain words, when no bare command does.
    pub remediation: Option<String>,
}

impl Remedy {
    /// What readmits a seat whose own fix is `fix`, or what ends `failure`
    /// where that is why it does not work.
    pub fn of(fix: &SeatFix, failure: Option<&RefreshFailure>) -> Self {
        let Some(failure) = failure else {
            return Self::own(fix);
        };
        let remediation = match failure.reason {
            RenewalFailureReason::Refused => return Self::own(fix),
            RenewalFailureReason::Network => network_advice(failure).to_string(),
            RenewalFailureReason::TokenEndpoint => and_sign_in(retry_advice(failure), fix),
            RenewalFailureReason::CredentialsLocked => END_THE_HOLDER.to_string(),
            RenewalFailureReason::NotSaved => then_saved(MAKE_WRITABLE),
            RenewalFailureReason::CredentialsDamaged => {
                then_saved(UnreadableLogins::Damaged.repair())
            }
            RenewalFailureReason::CredentialsUnreadable => {
                then_saved(UnreadableLogins::NotPermitted.repair())
            }
        };
        Self {
            fix: None,
            remediation: Some(remediation),
        }
    }

    fn own(fix: &SeatFix) -> Self {
        Self {
            fix: fix.bare_command(),
            remediation: fix.correction(),
        }
    }
}

const END_THE_HOLDER: &str = "end the other routectl process that is suspended or hangs; the \
     login is then saved by itself";
const MAKE_WRITABLE: &str =
    "make sure credentials.json can be written (free disk space, write permission)";

fn then_saved(repair: &str) -> String {
    format!(
        "{repair}; routectl then saves the login by itself, usually within a minute. Do not \
         restart routectl before that"
    )
}

const fn network_advice(failure: &RefreshFailure) -> &'static str {
    if failure.is_retried {
        "check the network connection; routectl tries again by itself"
    } else {
        "check the network connection, then restart routectl"
    }
}

const fn retry_advice(failure: &RefreshFailure) -> &'static str {
    if failure.is_retried {
        "routectl tries again by itself"
    } else {
        "restart routectl"
    }
}

/// `advice`, then the login command if that does not help, or the sentence for
/// a seat whose command cannot be quoted.
fn and_sign_in(advice: &str, fix: &SeatFix) -> String {
    backtick_quotable(fix.bare_command()).map_or_else(
        || format!("{advice}; {}", fix.remediation()),
        |command| format!("{advice}; if this goes on, run `{command}`"),
    )
}

/// [`Remedy::of`] as one sentence.
pub fn remedy_sentence(fix: &SeatFix, failure: Option<&RefreshFailure>) -> String {
    match Remedy::of(fix, failure) {
        Remedy {
            fix: None,
            remediation: Some(remediation),
        } => remediation,
        Remedy { .. } => fix.remediation(),
    }
}

/// Why the refresh fails, in brackets because a verdict can go on after it.
pub(super) fn in_brackets(failure: &RefreshFailure) -> String {
    let words = match failure.reason {
        RenewalFailureReason::Network => "no answer from the provider's login server",
        RenewalFailureReason::TokenEndpoint => "the provider's login server did not renew it",
        RenewalFailureReason::Refused => "the provider refused the stored login",
        RenewalFailureReason::CredentialsLocked => {
            "the renewed login waits to be saved: another routectl process has locked the \
             credentials file"
        }
        RenewalFailureReason::NotSaved => "the renewed login could not be saved",
        RenewalFailureReason::CredentialsDamaged => {
            "the renewed login could not be saved: credentials.json is damaged or from another routectl version"
        }
        RenewalFailureReason::CredentialsUnreadable => unreadable_words(cfg!(unix)),
    };
    format!(" ({words})")
}

const fn unreadable_words(has_modes: bool) -> &'static str {
    if has_modes {
        "the renewed login could not be saved: credentials.json cannot be read by routectl or is \
         open to other users"
    } else {
        "the renewed login could not be saved: credentials.json cannot be read by routectl"
    }
}

/// `failure` where it explains why a credential in `state` does not work, or
/// soon will not. A login that is missing, was revoked or is set aside after a
/// rejection has a cause of its own, whatever its last refresh failed on.
pub fn failure_behind<'a>(
    state: &CredentialState,
    failure: Option<&'a RefreshFailure>,
) -> Option<&'a RefreshFailure> {
    failure.filter(|_| match state {
        CredentialState::Usable
        | CredentialState::Unusable {
            cause: UnusableCause::Unreadable | UnusableCause::Expired,
            ..
        } => true,
        CredentialState::Unusable {
            cause: UnusableCause::NotLoggedIn | UnusableCause::Revoked,
            ..
        }
        | CredentialState::Parked { .. } => false,
    })
}
