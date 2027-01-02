//! The current failure of each login's renewal, as the status surfaces show
//! it. In memory only: a restart starts with none.

use std::collections::BTreeMap;
use std::sync::{Arc, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::oauth::OAuthError;
use crate::oauth::types::unix_now;

use super::{IssuedToken, Login, OAuthStore, SeatRefresh};

/// Why the renewal of a login fails at present. Never an error text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenewalFailureReason {
    /// The token endpoint gave no answer.
    Network,
    /// The token endpoint answered with neither a token nor a refusal.
    TokenEndpoint,
    /// The token endpoint finally refused the stored refresh token.
    Refused,
    /// The renewed login waits for the credentials file, which another
    /// process keeps locked.
    CredentialsLocked,
    /// The renewed login could not be written to the credentials file.
    NotSaved,
    /// The renewed login could not be saved, because the credentials file does
    /// not parse or has another schema version.
    CredentialsDamaged,
    /// The renewed login could not be saved, because the credentials file may
    /// not be read, or other users can read it.
    CredentialsUnreadable,
}

impl RenewalFailureReason {
    /// The reason a token call failed with `err`.
    pub(super) const fn of_call(err: &OAuthError) -> Self {
        match err {
            OAuthError::Network(_) => Self::Network,
            OAuthError::RefreshExpired(_) => Self::Refused,
            OAuthError::TokenEndpoint(_)
            | OAuthError::UnknownProvider(_)
            | OAuthError::NotLoggedIn(_)
            | OAuthError::SchemaMismatch { .. }
            | OAuthError::CorruptedFile { .. }
            | OAuthError::Degraded(_)
            | OAuthError::LoginTimeout(_)
            | OAuthError::StateMismatch(_)
            | OAuthError::Locked
            | OAuthError::LoginNotSaved(_)
            | OAuthError::RenewalNotSaved
            | OAuthError::ProjectIdNotUpdated
            | OAuthError::Io(_)
            | OAuthError::NotPermitted(_)
            | OAuthError::Internal(_) => Self::TokenEndpoint,
        }
    }

    /// The reason a renewed login could not be saved, which failed with `err`.
    pub(super) const fn of_save(err: &OAuthError) -> Self {
        match err {
            OAuthError::CorruptedFile { .. } | OAuthError::SchemaMismatch { .. } => {
                Self::CredentialsDamaged
            }
            OAuthError::Locked => Self::CredentialsLocked,
            OAuthError::NotPermitted(_) => Self::CredentialsUnreadable,
            OAuthError::Io(_)
            | OAuthError::Internal(_)
            | OAuthError::Degraded(_)
            | OAuthError::NotLoggedIn(_)
            | OAuthError::UnknownProvider(_)
            | OAuthError::LoginTimeout(_)
            | OAuthError::StateMismatch(_)
            | OAuthError::TokenEndpoint(_)
            | OAuthError::RefreshExpired(_)
            | OAuthError::LoginNotSaved(_)
            | OAuthError::RenewalNotSaved
            | OAuthError::ProjectIdNotUpdated
            | OAuthError::Network(_) => Self::NotSaved,
        }
    }

    /// The machine form.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Network => "network",
            Self::TokenEndpoint => "token_endpoint",
            Self::Refused => "refresh_expired",
            Self::CredentialsLocked => "credentials_locked",
            Self::NotSaved => "credentials_file",
            Self::CredentialsDamaged => "credentials_damaged",
            Self::CredentialsUnreadable => "credentials_unreadable",
        }
    }
}

/// The current run of failed renewals of one login.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RenewalFailure {
    /// When the run began, in epoch milliseconds.
    pub since_ms: i64,
    /// Why the latest renewal failed.
    pub reason: RenewalFailureReason,
}

/// The latest failed renewal of a login, and the token it failed to replace.
#[derive(Debug)]
pub(super) struct FailedRenewal {
    failure: RenewalFailure,
    token: Arc<IssuedToken>,
    /// Whether it was due when the renewal failed.
    was_due: bool,
    /// The token served since, and was rejected again after that.
    is_over: bool,
}

impl FailedRenewal {
    /// Whether the login still fails to renew. A token that was not due was
    /// renewed because an upstream rejected it, and that is over once it
    /// serves.
    fn holds(&self) -> bool {
        !self.is_over && (self.was_due || self.token.is_rejected())
    }
}

impl SeatRefresh {
    fn failure(&self) -> MutexGuard<'_, Option<FailedRenewal>> {
        self.failure.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Note that `token` was rejected. A failure from before it last served is
    /// over, unless it keeps the token from being renewed now; see
    /// [`Self::note_attempt`].
    pub(super) fn note_rejection(&self, token: &IssuedToken) {
        let mut failure = self.failure();
        if let Some(failed) = failure.as_mut() {
            failed.is_over = !failed.holds();
        }
        token.note_rejection();
    }

    /// Note that a renewal is asked for, which the pause after the latest
    /// failure prevents if `is_paused`.
    pub(super) fn note_attempt(&self, is_paused: bool) {
        let mut failure = self.failure();
        if !is_paused {
            failure.take_if(|failed| failed.is_over);
        } else if let Some(failed) = failure.as_mut() {
            failed.is_over = false;
        }
    }

    /// When a failure of now began: with the run of failures it goes on from,
    /// or when a new token started to wait for the credentials file.
    pub(super) fn failing_since_ms(&self) -> i64 {
        let waits_since = self.waiting_save.borrow().as_ref().map(|w| w.since_ms);
        self.failure()
            .as_ref()
            .filter(|failed| failed.holds())
            .map(|failed| failed.failure.since_ms)
            .or(waits_since)
            .unwrap_or_else(epoch_ms_now)
    }

    /// Note that the renewal of `login` failed.
    pub(super) fn note_failure(&self, (record, token): &Login, reason: RenewalFailureReason) {
        let since_ms = self.failing_since_ms();
        *self.failure() = Some(FailedRenewal {
            failure: RenewalFailure { since_ms, reason },
            token: token.clone(),
            was_due: record.is_due(unix_now()),
            is_over: false,
        });
    }

    /// The failure that holds now: a new token that has waited for the
    /// credentials file for longer than one update of it does, or a failed
    /// renewal, see [`FailedRenewal::holds`].
    fn current_failure(&self) -> Option<RenewalFailure> {
        let waiting = self.waiting_save.borrow().clone();
        let failure = self.failure();
        let failed = failure.as_ref().filter(|failed| failed.holds());
        if let Some(waiting) = waiting.filter(|w| w.is_overdue && !w.replaces.is_replaced()) {
            let since_ms = failed.map_or(waiting.since_ms, |failed| failed.failure.since_ms);
            return Some(RenewalFailure {
                since_ms,
                reason: RenewalFailureReason::CredentialsLocked,
            });
        }
        failed.map(|failed| failed.failure)
    }
}

impl OAuthStore {
    /// Every login whose renewal fails at present or whose renewed login is not
    /// saved, by seat key. A refused refresh token comes first, because no save
    /// cures it. Waits for no token call, no write of the credentials file and
    /// no reader of it.
    #[must_use]
    pub fn renewal_failures(&self) -> BTreeMap<String, RenewalFailure> {
        let seats: Vec<(String, Arc<SeatRefresh>)> = self
            .inner
            .refresh_locks
            .lock()
            .expect("refresh_locks mutex poisoned")
            .iter()
            .map(|(seat, refresh)| (seat.clone(), refresh.clone()))
            .collect();
        let mut failures = self.inner.unsaved.failures();
        for (seat, refresh) in seats {
            if let Some(failure) = refresh.current_failure()
                && (failure.reason == RenewalFailureReason::Refused
                    || !failures.contains_key(&seat))
            {
                failures.insert(seat, failure);
            }
        }
        failures
    }

    pub(super) fn forget_renewal_failure(&self, seat: &str) {
        let refresh = self
            .inner
            .refresh_locks
            .lock()
            .expect("refresh_locks mutex poisoned")
            .get(seat)
            .cloned();
        if let Some(refresh) = refresh {
            *refresh.failure() = None;
        }
    }
}

pub(super) fn epoch_ms_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| {
            i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
        })
}
