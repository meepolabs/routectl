//! The logins a router dispatches on that the credential store cannot supply:
//! none is stored, or the file that holds them cannot be read. A provider on
//! an `oauth://` login builds without reading it, so the build reads the store
//! for each and the account is marked like that of a placeholder seat.
//!
//! The reading never renews a token: an expired login is stored.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Instant;

use routectl_auth::{SecretRef, SecretStore, StoredLogin};

use super::Router;
use crate::resolved::ResolvedModel;
use crate::runtime_state::{AccountReset, MarkOutcome, UnusableCause};
use crate::seat_pool::seat_identity;

/// Why each login account cannot be used as stored, `None` for one that is
/// stored.
pub type LoginReadings = BTreeMap<String, Option<UnusableCause>>;

/// The login of every dispatch target in `models`, by credential account.
fn logins_of(models: &BTreeMap<String, Arc<ResolvedModel>>) -> BTreeMap<String, SecretRef> {
    models
        .values()
        .flat_map(|model| match model.seats.as_deref() {
            None => vec![model.auth_secret_ref.as_ref()],
            Some(seats) => seats.iter().map(|s| s.auth_secret_ref.as_ref()).collect(),
        })
        .filter_map(|login| Some((seat_identity(login)?, login?.clone())))
        .collect()
}

/// Read each login of `models` once from `secrets`.
pub async fn read_logins(
    models: &BTreeMap<String, Arc<ResolvedModel>>,
    secrets: &dyn SecretStore,
) -> LoginReadings {
    let mut readings = LoginReadings::new();
    for (account, login) in logins_of(models) {
        let cause = match secrets.stored_login(&login).await {
            Ok(StoredLogin::Present) => None,
            Ok(StoredLogin::Missing) => Some(UnusableCause::NotLoggedIn),
            Ok(StoredLogin::Unreadable(_)) | Err(_) => Some(UnusableCause::Unreadable),
        };
        readings.insert(account, cause);
    }
    readings
}

impl Router {
    /// Retain what the build read of each login and mark those it could not
    /// use, on this Router's own account map and without a transition log, as
    /// [`Self::install_pool_reports`] does for placeholder seats.
    pub fn install_login_readings(&mut self, readings: LoginReadings) {
        self.login_readings = readings;
        for (account, cause) in self.login_marks() {
            self.mark_credential_unusable_quietly(&account, cause, None);
        }
    }

    /// Each login the build could not use that no placeholder seat holds.
    pub(super) fn login_marks(&self) -> Vec<(String, UnusableCause)> {
        self.login_readings
            .iter()
            .filter(|(account, _)| !self.is_placeholder_account(account))
            .filter_map(|(account, cause)| Some((account.clone(), (*cause)?)))
            .collect()
    }

    /// Whether the build read `account` as a login it could not use.
    pub(super) fn is_login_read_unusable(&self, account: &str) -> bool {
        self.login_readings
            .get(account)
            .is_some_and(Option::is_some)
    }

    /// Read the logins this Router dispatches on again and settle their marks.
    /// A credentials reload calls it on the live Router, so a mark follows the
    /// stored logins also when the rebuild the reload asks for fails. `removed`
    /// names the logins whose stored record that reload took away.
    pub async fn settle_stored_logins(
        &self,
        secrets: &dyn SecretStore,
        removed: &BTreeSet<String>,
    ) {
        let readings = read_logins(&self.resolved_models, secrets).await;
        self.settle_login_marks(&readings, removed);
    }

    /// Mark each login `readings` names as unusable, `removed` naming those
    /// whose stored record a reload took away, and reset the account of
    /// each stored one that was marked because it was not. A mark with another
    /// cause outlives a login that is merely stored. A placeholder seat keeps
    /// the cause its probe gave it: the login can be stored and yet have
    /// failed to renew, and only a rebuild readmits the seat. Its removed login
    /// takes the outcomes still in flight from it along all the same.
    pub(super) fn settle_login_marks(&self, readings: &LoginReadings, removed: &BTreeSet<String>) {
        for (account, reading) in readings {
            if self.is_placeholder_account(account) {
                if removed.contains(account) {
                    self.void_outcomes_in_flight(account);
                }
                continue;
            }
            if let Some(cause) = reading {
                self.mark_login_gone(account, *cause, removed.contains(account));
            } else {
                self.readmit_stored_login(account);
            }
        }
    }

    fn mark_login_gone(&self, account: &str, cause: UnusableCause, is_removed: bool) {
        let outcome = self
            .credential_accounts
            .lock()
            .entry(account.to_string())
            .or_default()
            .mark_login_gone(cause, Instant::now(), is_removed);
        if outcome == MarkOutcome::Transitioned {
            self.log_seat_unusable(account, cause);
        }
    }

    fn void_outcomes_in_flight(&self, account: &str) {
        self.credential_accounts
            .lock()
            .entry(account.to_string())
            .or_default()
            .start_generation();
    }

    fn readmit_stored_login(&self, account: &str) {
        let reset = {
            let mut records = self.credential_accounts.lock();
            records
                .get_mut(account)
                .filter(|record| {
                    record.unusable().is_some_and(|mark| {
                        matches!(
                            mark.cause,
                            UnusableCause::NotLoggedIn | UnusableCause::Unreadable
                        )
                    })
                })
                .map(|record| AccountReset {
                    account: account.to_string(),
                    outcome: record.reset(),
                })
        };
        self.log_recovered_resets(reset.as_slice());
    }
}

#[cfg(test)]
#[path = "stored_logins_tests.rs"]
mod tests;
