//! Account credential park: the router side of an account whose upstream
//! rejected the credential itself. Parks on a typed reason, lifts on a success
//! through any model on the account, and lifts on a reload that may have
//! changed the account's credential. The
//! per-account record is [`crate::runtime_state::AccountCredential`]; the
//! model gate it feeds is [`crate::runtime_state::ProviderState`].
//!
//! Lock order: the account map (`Router::credential_accounts`) before any
//! `ProviderState` slot. Admission and success settlement hold both, in that
//! order, so a park and a lift are each atomic with the model gate they
//! decide. Every other path takes one lock alone: readers copy the park out
//! and release the map before locking a slot, and the breaker, RPM and
//! half-open release paths never touch the map. Nothing takes the map while
//! holding a slot.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Instant;

use routectl_core::{EligibilityReason, Error, UpstreamReason, sanitize_for_log};

use super::Router;
use super::runtime_gate::ProbeSlotGuard;
use crate::config::Config;
use crate::pool_build::KnownPoolMembers;
use crate::runtime_state::{
    AccountCredential, AccountReset, MarkOutcome, RefreshSettlement, SuccessSettlement, Unusable,
    UnusableCause,
};
use crate::seat_pool::is_login_account;

/// Every credential account's park and generation, keyed by
/// [`crate::seat_pool::credential_account`]. Shared whole across a hot-reload,
/// so an account that leaves the config keeps its (inert) record until the
/// process restarts; the keyspace is bounded by the accounts ever configured.
pub(super) type CredentialAccounts = BTreeMap<String, AccountCredential>;

/// An account the outgoing Router held as a placeholder seat, and the
/// unusable mark its record held at carry-over.
#[derive(Debug, Clone)]
pub(super) struct CarriedPlaceholder {
    account: String,
    unusable: Option<Unusable>,
}

/// The `gate_kind` a credential-parked refusal is logged under.
pub(super) const CREDENTIAL_PARKED_GATE_KIND: &str = "credential_parked";

/// The `gate_kind` a credential-unusable refusal is logged under.
pub(super) const CREDENTIAL_UNUSABLE_GATE_KIND: &str = "credential_unusable";

#[cfg(test)]
type SettleHook = Box<dyn FnOnce()>;

#[cfg(test)]
thread_local! {
    static WITHIN_SUCCESS_SETTLE: std::cell::RefCell<Option<SettleHook>> =
        const { std::cell::RefCell::new(None) };
}

/// Run `hook` once, on the next success settlement made by this thread,
/// after the breaker success is recorded and before the park is cleared.
/// Lets a test stand in for a concurrent rejection landing inside that
/// window. Thread-local, so it needs a current-thread runtime.
#[cfg(test)]
pub(super) fn set_within_success_settle_hook(hook: impl FnOnce() + 'static) {
    WITHIN_SUCCESS_SETTLE.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
}

#[cfg(test)]
fn run_within_success_settle_hook() {
    let hook = WITHIN_SUCCESS_SETTLE.with(|slot| slot.borrow_mut().take());
    if let Some(hook) = hook {
        hook();
    }
}

/// The refusal the credential-parked `account` answers with, its wait read
/// against `now`, the admission's own instant. A park that has already lapsed
/// refuses only because its single re-test is in flight, whose outcome
/// decides the recovery, so its wait is unknown.
pub(super) fn parked_seat_error(account: Option<&str>, until: Instant, now: Instant) -> Error {
    Error::LocallyUnavailable {
        reason: EligibilityReason::AccountParked,
        retry_after: (until > now).then(|| until.saturating_duration_since(now)),
        stored_login: is_login_account(account),
    }
}

/// The refusal `account` answers with while its credential is unusable. No
/// wait is known: only a credential change readmits the account.
pub(super) fn unusable_seat_error(account: Option<&str>) -> Error {
    Error::LocallyUnavailable {
        reason: EligibilityReason::CredentialUnusable,
        retry_after: None,
        stored_login: is_login_account(account),
    }
}

/// Refuse a placeholder seat: it has no provider to dial, whatever its
/// account record says, so it answers the unusable refusal, logged here and
/// returned for the walk to fold like any other gate refusal.
#[must_use]
pub(super) fn refuse_placeholder_seat(
    provider: &str,
    model: &str,
    account: Option<&str>,
    message: &'static str,
) -> Error {
    let refusal = unusable_seat_error(account);
    log_gate_refusal(
        provider,
        model,
        CREDENTIAL_UNUSABLE_GATE_KIND,
        &refusal,
        message,
    );
    refusal
}

/// Fold a gate refusal into the chain's running error. Any held error that is
/// not a local refusal (a dialed target's real error) is kept. Between local
/// refusals the reason and the wait fold independently: the reason with the
/// higher [`EligibilityReason::priority`] names the refusal, and the wait is
/// the earliest known one, so a refusal with an unknown wait never erases a
/// known one. The fold is about a stored login when a refusal with the kept
/// reason is.
pub(super) fn merge_gate_refusal(last_err: &mut Option<Error>, refusal: Error) {
    match (last_err.as_ref(), refusal) {
        (None, refusal) => *last_err = Some(refusal),
        (
            Some(Error::LocallyUnavailable {
                reason: held_reason,
                retry_after: held_wait,
                stored_login: held_login,
            }),
            Error::LocallyUnavailable {
                reason,
                retry_after,
                stored_login,
            },
        ) => {
            let (reason, stored_login) = match reason.priority().cmp(&held_reason.priority()) {
                Ordering::Greater => (reason, stored_login),
                Ordering::Equal => (reason, *held_login || stored_login),
                Ordering::Less => (*held_reason, *held_login),
            };
            let retry_after = match (*held_wait, retry_after) {
                (Some(held), Some(new)) => Some(held.min(new)),
                (held, new) => held.or(new),
            };
            *last_err = Some(Error::LocallyUnavailable {
                reason,
                retry_after,
                stored_login,
            });
        }
        _ => {}
    }
}

/// Log a gate refusal. A credential park or an unusable credential refuses
/// every request until it lifts, and its transition is logged where it is
/// set, so their refusals log at DEBUG; every other gate kind stays a WARN.
pub(super) fn log_gate_refusal(
    provider: &str,
    model: &str,
    gate_kind: &'static str,
    gate_err: &Error,
    message: &'static str,
) {
    if gate_kind == CREDENTIAL_PARKED_GATE_KIND || gate_kind == CREDENTIAL_UNUSABLE_GATE_KIND {
        tracing::debug!(
            provider = %sanitize_for_log(provider),
            model = %sanitize_for_log(model),
            gate_kind,
            error = ?gate_err,
            "{message}",
        );
    } else {
        tracing::warn!(
            provider = %sanitize_for_log(provider),
            model = %sanitize_for_log(model),
            gate_kind,
            error = ?gate_err,
            "{message}",
        );
    }
}

/// The names of the `[providers]` entries present in either config whose
/// entry is not identical in both. Entries are compared serialized, whole,
/// so no field can be missed; an entry that fails to serialize counts as
/// changed.
pub(super) fn changed_provider_entries<'a>(
    previous: &'a Config,
    next: &'a Config,
) -> impl Iterator<Item = &'a str> {
    let names: BTreeSet<&str> = previous
        .providers
        .keys()
        .chain(next.providers.keys())
        .map(String::as_str)
        .collect();
    names.into_iter().filter(|name| {
        match (previous.providers.get(*name), next.providers.get(*name)) {
            (Some(before), Some(after)) => {
                match (serde_json::to_value(before), serde_json::to_value(after)) {
                    (Ok(before), Ok(after)) => before != after,
                    _ => true,
                }
            }
            _ => true,
        }
    })
}

impl Router {
    /// The credential account of a target egressing through `provider_name`
    /// with OAuth seat identity `seat`. The forwarded fact is read off the
    /// operator's entry through the accessor chain expansion derives
    /// `DispatchTarget::use_forwarded_credential` from, so every reader
    /// (dispatch, status, sticky placement, background probes) names one
    /// account for one target.
    pub(super) fn credential_account_for(
        &self,
        provider_name: &str,
        seat: Option<&str>,
    ) -> Option<String> {
        let forwarded = self
            .config
            .providers
            .get(provider_name)
            .is_some_and(|entry| entry.forwarded_base_url().is_some());
        crate::seat_pool::credential_account(seat, provider_name, forwarded)
    }

    /// The credential account of a non-pooled target, which carries no
    /// precomputed seat account.
    pub(super) fn direct_target_account(&self, target: &super::DispatchTarget) -> Option<Arc<str>> {
        self.credential_account_for(&target.provider_name, target.seat.as_deref())
            .map(Arc::from)
    }

    /// A copy of `account`'s record, read under the account lock and released
    /// before the caller locks any model slot. `None` for no account or an
    /// account with no record yet.
    pub(super) fn account_record(&self, account: Option<&str>) -> Option<AccountCredential> {
        let account = account?;
        self.credential_accounts.lock().get(account).copied()
    }

    /// Register `account` and return its current credential generation. A
    /// consumer that will act on delayed evidence (a refresh, a credential
    /// read) acquires the generation before gathering it and passes it to
    /// [`Self::mark_credential_unusable`] or
    /// [`Self::credential_refreshed_in_generation`]. The record is created
    /// when absent, so a reset landing between the acquire and the outcome
    /// advances this record and the outcome is stale.
    pub fn acquire_credential_generation(&self, account: &str) -> u64 {
        self.credential_accounts
            .lock()
            .entry(account.to_string())
            .or_default()
            .generation()
    }

    /// Run `f` while `account`'s credential generation is still `generation`,
    /// or return `None` without running it. Reads the record and creates none:
    /// an account with no record never handed out a generation, so nothing
    /// observed for it is current. The account map stays locked while `f`
    /// runs, so a reset cannot land between the check and `f`'s effect; `f`
    /// must not take the account map or a model slot.
    pub(super) fn under_current_generation<R>(
        &self,
        account: &str,
        generation: u64,
        f: impl FnOnce() -> R,
    ) -> Option<R> {
        let records = self.credential_accounts.lock();
        let is_current = records
            .get(account)
            .is_some_and(|record| record.generation() == generation);
        is_current.then(f)
    }

    /// Mark `account`'s credential unusable for `cause`. With
    /// `Some(generation)` (from [`Self::acquire_credential_generation`]) the
    /// mark applies only while that credential generation is current, so
    /// evidence gathered before a reload or a successful refresh cannot mark
    /// the newer credential; `None` marks unconditionally. The record is
    /// created when absent, so a later reload has a mark to clear. A re-mark
    /// with the same cause keeps the original `since` and reports
    /// [`MarkOutcome::Unchanged`]; a new or different cause reports
    /// [`MarkOutcome::Transitioned`]. The account then refuses every
    /// admission until a reload resets it, or, for an expired mark, a
    /// successful refresh or a check that finds the token valid clears it.
    ///
    /// A transition logs one `seat_unusable` WARN; an unchanged or stale mark
    /// logs nothing, so repeated evidence for the same cause stays quiet.
    pub fn mark_credential_unusable(
        &self,
        account: &str,
        cause: UnusableCause,
        generation: Option<u64>,
    ) -> MarkOutcome {
        let outcome = self.mark_credential_unusable_quietly(account, cause, generation);
        if outcome == MarkOutcome::Transitioned {
            self.log_seat_unusable(account, cause);
        }
        outcome
    }

    /// [`Self::mark_credential_unusable`] without the transition log, for a
    /// mark on an account map no request reads yet.
    pub(super) fn mark_credential_unusable_quietly(
        &self,
        account: &str,
        cause: UnusableCause,
        generation: Option<u64>,
    ) -> MarkOutcome {
        self.credential_accounts
            .lock()
            .entry(account.to_string())
            .or_default()
            .mark_unusable(cause, Instant::now(), generation)
    }

    /// Settle a successful refresh of `account`'s credential observed under
    /// `generation`, in one critical section: while `generation` is current
    /// the account starts a new generation, fencing out every outcome still
    /// in flight from the old credential, and an expired mark is cleared; a
    /// mark with another cause stays. A stale `generation` changes nothing.
    /// Clearing an expired mark logs one `seat_recovered` INFO.
    pub fn credential_refreshed_in_generation(
        &self,
        account: &str,
        generation: u64,
    ) -> RefreshSettlement {
        let settlement = self
            .credential_accounts
            .lock()
            .entry(account.to_string())
            .or_default()
            .refreshed_in_generation(generation);
        if let RefreshSettlement::Settled {
            cleared_expired: true,
            ..
        } = settlement
        {
            self.log_seat_recovered(account, UnusableCause::Expired);
        }
        settlement
    }

    /// Settle a check that found `account`'s stored token valid: while the
    /// `generation` acquired before the check is current, an expired mark is
    /// cleared, with one `seat_recovered` INFO. Any other mark, a park and
    /// the generation itself stay as they are. A placeholder keeps its mark:
    /// it has no provider, so only a rebuild can readmit it.
    pub fn credential_valid_in_generation(&self, account: &str, generation: u64) {
        if self.is_placeholder_account(account) {
            return;
        }
        let cleared = self
            .credential_accounts
            .lock()
            .get_mut(account)
            .is_some_and(|record| record.clear_expired_in_generation(generation));
        if cleared {
            self.log_seat_recovered(account, UnusableCause::Expired);
        }
    }

    /// The credential account of the dispatch target keyed by `state_key`,
    /// resolved through the targets chain expansion builds. Test seams only:
    /// dispatch carries the account on its target.
    #[cfg(any(test, feature = "test-utils"))]
    fn account_for_state_key(&self, state_key: &str) -> Option<String> {
        self.resolved_models
            .values()
            .flat_map(|model| self.projection_targets(model))
            .find(|target| target.state_key == state_key)
            .and_then(|target| target.account.as_deref().map(str::to_string))
    }

    /// [`Self::account_for_state_key`] for the router's other test seams.
    #[cfg(test)]
    pub(super) fn account_for_state_key_in_tests(&self, state_key: &str) -> Option<String> {
        self.account_for_state_key(state_key)
    }

    /// Park the credential account of the target keyed by `state_key` until
    /// `until`, returning `false` when no such target or account exists. Test
    /// seam for the reload and dispatch tests that need a parked (or already
    /// lapsed) account without driving an upstream rejection.
    #[cfg(any(test, feature = "test-utils"))]
    #[doc(hidden)]
    pub fn park_credential_for_tests(
        &self,
        state_key: &str,
        reason: routectl_core::UpstreamReason,
        until: Instant,
    ) -> bool {
        let Some(account) = self.account_for_state_key(state_key) else {
            return false;
        };
        self.credential_accounts
            .lock()
            .entry(account)
            .or_default()
            .park_until(reason, until);
        true
    }

    /// [`Self::mark_credential_unusable`] on the account of the target keyed
    /// by `state_key`, unconditionally, returning `false` when no such target
    /// or account exists. Test seam for dispatch and status tests that need
    /// an unusable seat without producing the evidence that marks one.
    #[cfg(any(test, feature = "test-utils"))]
    #[doc(hidden)]
    pub fn mark_credential_unusable_for_tests(
        &self,
        state_key: &str,
        cause: UnusableCause,
    ) -> bool {
        self.account_for_state_key(state_key)
            .is_some_and(|account| {
                self.mark_credential_unusable(&account, cause, None)
                    .applied()
            })
    }

    /// [`Self::lift_credential_parks`] on the account of the target keyed by
    /// `state_key`, returning `false` when no such target or account exists.
    /// Test seam standing in for the reload that changed the credential.
    #[cfg(any(test, feature = "test-utils"))]
    #[doc(hidden)]
    pub fn reset_credential_for_tests(&self, state_key: &str) -> bool {
        self.account_for_state_key(state_key)
            .is_some_and(|account| {
                self.credential_accounts
                    .lock()
                    .get_mut(&account)
                    .map(AccountCredential::reset)
                    .is_some()
            })
    }

    /// The current credential generation of the account of the target keyed
    /// by `state_key`, read without admitting anything or creating a
    /// record; 0 when the account has none. Test seam.
    #[cfg(any(test, feature = "test-utils"))]
    #[doc(hidden)]
    pub fn credential_generation_for_tests(&self, state_key: &str) -> u64 {
        self.account_for_state_key(state_key)
            .and_then(|account| self.credential_accounts.lock().get(&account).copied())
            .map_or(0, |record| record.generation())
    }

    /// Whether `account` holds a credential record, read without creating
    /// one. Test seam.
    #[cfg(any(test, feature = "test-utils"))]
    #[doc(hidden)]
    pub fn has_credential_record_for_tests(&self, account: &str) -> bool {
        self.credential_accounts.lock().contains_key(account)
    }

    /// Admit one client dispatch on `state_key` through the real gate and
    /// return the credential generation the admission captured, or `None`
    /// when the gate refused. Test seam for holding an admitted attempt
    /// across a reload; the attempt's rejection is then settled with
    /// [`Self::settle_credential_rejection_for_tests`].
    #[cfg(any(test, feature = "test-utils"))]
    #[doc(hidden)]
    pub fn admit_for_credential_tests(&self, state_key: &str) -> Option<u64> {
        let account = self.account_for_state_key(state_key);
        let (refusal, mut guard) = self.admit_client(state_key, account.as_deref());
        guard.release();
        refusal.is_none().then(|| guard.credential_generation())
    }

    /// Settle a terminal rejection `err` of a client attempt admitted under
    /// `generation`, exactly as a dispatch surface does, returning whether it
    /// parked the account.
    #[cfg(any(test, feature = "test-utils"))]
    #[doc(hidden)]
    pub fn settle_credential_rejection_for_tests(
        &self,
        state_key: &str,
        err: &Error,
        generation: u64,
    ) -> bool {
        let account = self.account_for_state_key(state_key);
        self.park_credential_on_rejection(account.as_deref(), err, false, generation)
    }

    /// Reset each of `accounts`: lift its credential park, clear its unusable
    /// mark and start a new credential generation, returning one
    /// [`AccountReset`] per account reset, in the order named. The generation
    /// advances even on an account with no park or mark, so an attempt
    /// admitted (or a generation acquired) before this call cannot park or
    /// mark its account after it. An account with no record has neither an
    /// attempt in flight nor an acquired generation, so it is skipped rather
    /// than given one. Each cleared unusable mark logs one `seat_recovered`
    /// INFO.
    pub fn lift_credential_parks<I>(&self, accounts: I) -> Vec<AccountReset>
    where
        I: IntoIterator,
        I::Item: AsRef<str>,
    {
        let resets: Vec<AccountReset> = {
            let mut records = self.credential_accounts.lock();
            accounts
                .into_iter()
                .filter_map(|account| {
                    let account = account.as_ref();
                    records.get_mut(account).map(|record| AccountReset {
                        account: account.to_string(),
                        outcome: record.reset(),
                    })
                })
                .collect()
        };
        self.log_recovered_resets(&resets);
        resets
    }

    /// [`Self::lift_credential_parks`] over the OAuth seats among `seats`,
    /// skipping any name shaped like a `[providers]` entry account. A
    /// credentials-file key is not validated against the seat grammar, so a
    /// key starting with the separator would otherwise name an entry account,
    /// whose credential the credentials file does not hold.
    pub fn lift_oauth_credential_parks<I>(&self, seats: I) -> Vec<AccountReset>
    where
        I: IntoIterator,
        I::Item: AsRef<str>,
    {
        self.lift_credential_parks(
            seats
                .into_iter()
                .filter(|seat| !crate::seat_pool::is_entry_account(seat.as_ref())),
        )
    }

    /// Reset every `[providers]` entry account whose entry differs between
    /// `previous` and `next`, the configs either side of a config reload: an
    /// entry added, removed, or changed in any field. An unchanged entry's
    /// credential ref is unchanged, so its park and generation stay; a secret
    /// rotated behind an unchanged ref waits for the park's re-test. An
    /// account this Router built as a placeholder seat is never reset: its
    /// unusable mark is the build's own evidence about the new entry. An
    /// OAuth seat's credential lives in the credentials file, whose own
    /// reload lifts it.
    pub fn lift_entry_credential_parks(
        &self,
        previous: &Config,
        next: &Config,
    ) -> Vec<AccountReset> {
        let accounts: Vec<String> = changed_provider_entries(previous, next)
            .filter_map(|entry| self.credential_account_for(entry, None))
            .filter(|account| !self.is_placeholder_account(account))
            .collect();
        self.lift_credential_parks(accounts)
    }

    /// Each account this Router holds as a placeholder seat, with the
    /// unusable mark its record holds now, each read under the account lock. An account with no record is skipped: a reset would skip
    /// it too.
    pub(super) fn carry_placeholder_records(&self) -> Vec<CarriedPlaceholder> {
        let records = self.credential_accounts.lock();
        self.placeholder_accounts()
            .filter_map(|account| {
                records.get(account).map(|record| CarriedPlaceholder {
                    account: account.to_string(),
                    unusable: record.unusable(),
                })
            })
            .collect()
    }

    /// Record `ready`, every placeholder account whose stored token can serve
    /// at this credentials reload, and return whether one of them could not at
    /// the reload before. An account left out may ask again later. One marked
    /// `revoked` is left out whatever time its token has left.
    #[must_use]
    pub fn note_ready_placeholders(&self, mut ready: BTreeSet<String>) -> bool {
        ready.retain(|account| {
            let mark = self
                .account_record(Some(account))
                .and_then(|r| r.unusable());
            mark.is_none_or(|mark| mark.cause != UnusableCause::Revoked)
        });
        let mut noted = self.ready_placeholder_accounts.lock();
        let has_new = !ready.is_subset(&noted);
        *noted = ready;
        has_new
    }

    /// Carry [`Self::note_ready_placeholders`]' record across a rebuild a
    /// credentials reload asked for: a login that stays a placeholder with a
    /// usable token would otherwise ask again at every reload. A config
    /// reload does not carry it.
    pub fn carry_over_ready_placeholders_from(&mut self, previous: &Self) {
        let noted = previous.ready_placeholder_accounts.lock().clone();
        *self.ready_placeholder_accounts.get_mut() = noted;
    }

    /// Every pool member a rebuild takes over unprobed: those of the accounts
    /// in `stored`, but for the logins [`Self::note_ready_placeholders`]
    /// recorded, whose probe makes no token call. The caller leaves out of
    /// `stored` every account without a stored record, whose probe makes none
    /// either and which this Router can hold as built when the rebuild for its
    /// logout failed, and every account whose record the rebuild must read.
    #[must_use]
    pub fn known_pool_members(&self, stored: &BTreeSet<String>) -> KnownPoolMembers {
        let ready = self.ready_placeholder_accounts.lock();
        let mut known = KnownPoolMembers::new();
        for report in &self.pool_reports {
            let model = report
                .models
                .iter()
                .find_map(|m| self.resolved_models.get(m));
            for seat in model.and_then(|m| m.seats.as_deref()).unwrap_or_default() {
                let placeholder = report
                    .placeholders
                    .iter()
                    .find(|placeholder| placeholder.member == seat.provider_name);
                let is_ready =
                    placeholder.is_some() && seat.account().is_some_and(|a| ready.contains(a));
                let is_stored = seat.account().is_some_and(|a| stored.contains(a));
                if is_ready || !is_stored {
                    continue;
                }
                let key = (report.pool.clone(), seat.provider_name.clone());
                known.insert(key, placeholder.map(|placeholder| placeholder.cause));
            }
        }
        known
    }

    /// Record the members this Router's build took over unprobed.
    pub fn install_known_pool_members(&mut self, known: Option<Arc<KnownPoolMembers>>) {
        self.known_pool_members = known;
    }

    /// Reset every account the outgoing Router held as a placeholder seat
    /// that this Router builds a target on and holds no placeholder on, unless
    /// the build could not use its login, while its record still holds the
    /// mark recorded at carry-over. Called at a reload's commit point ([`Self::commit_carried_state`]). An account no
    /// target of this Router uses is not reset, and neither is one marked
    /// again since the carry-over: that is newer evidence than the build. The
    /// carried accounts are taken on the first call, so a second resets
    /// nothing.
    pub(super) fn reset_readmitted_placeholder_accounts(&self) {
        let carried = std::mem::take(&mut *self.carried_placeholder_accounts.lock());
        let readmitted: Vec<CarriedPlaceholder> = carried
            .into_iter()
            .filter(|carried| {
                let may_reset = self.known_pool_members.is_none()
                    || carried
                        .unusable
                        .is_some_and(|mark| mark.cause != UnusableCause::Revoked);
                may_reset
                    && !self.is_placeholder_account(&carried.account)
                    && !self.is_login_read_unusable(&carried.account)
                    && self.has_built_target_on_account(&carried.account)
            })
            .collect();
        let resets: Vec<AccountReset> = {
            let mut records = self.credential_accounts.lock();
            readmitted
                .into_iter()
                .filter_map(|carried| {
                    let outcome = records
                        .get_mut(&carried.account)?
                        .reset_if_mark_unchanged(carried.unusable)?;
                    Some(AccountReset {
                        account: carried.account,
                        outcome,
                    })
                })
                .collect()
        };
        self.log_recovered_resets(&resets);
    }

    /// [`Self::lift_entry_credential_parks`] for a reload whose config drops
    /// `entry` from this Router's own. Test seam standing in for a config
    /// reload that changed that entry.
    #[cfg(test)]
    pub(super) fn lift_parks_for_entry_change_for_tests(&self, entry: &str) -> Vec<AccountReset> {
        let mut next = Config::clone(&self.config);
        assert!(
            next.providers.remove(entry).is_some(),
            "no provider entry {entry}"
        );
        self.lift_entry_credential_parks(&self.config, &next)
    }

    /// Park `account` when `err` carries a typed credential reason and the
    /// attempt's admission `generation` is still current, returning whether
    /// it parked. A probe never parks: a minimal availability request is not
    /// evidence about the account a client will use. No account (a forwarded
    /// credential) never parks. Called beside the breaker settle, never inside
    /// its debit gate, because a credential rejection classifies `Auth`, which
    /// does not debit. Leaves the half-open slot to the caller's probe guard.
    pub(super) fn park_credential_on_rejection(
        &self,
        account: Option<&str>,
        err: &Error,
        is_probe: bool,
        generation: u64,
    ) -> bool {
        if is_probe {
            return false;
        }
        let (Some(reason), Some(account)) = (err.upstream_reason(), account) else {
            return false;
        };
        let parked = self
            .credential_accounts
            .lock()
            .entry(account.to_string())
            .or_default()
            .park_in_generation(Instant::now(), reason, generation);
        if parked {
            tracing::warn!(
                account = %sanitize_for_log(account),
                reason = reason.as_str(),
                parked_for_secs = crate::runtime_state::CREDENTIAL_PARK_BACKSTOP.as_secs(),
                "seat credential rejected; parking the seat",
            );
        } else {
            tracing::debug!(
                account = %sanitize_for_log(account),
                reason = reason.as_str(),
                "seat credential rejected before a reload lifted its park; not parking",
            );
        }
        parked
    }

    /// Mark `account` unusable when the upstream refused its refresh token
    /// (`err` is the typed credential-invalid refresh failure) and the
    /// attempt's admission `generation` is still current, returning whether
    /// the account is now unusable. A probe never marks, and no account (a
    /// forwarded credential) never marks; any other refresh failure is not
    /// evidence the credential is gone.
    pub(super) fn mark_unusable_on_refused_refresh(
        &self,
        account: Option<&str>,
        err: &Error,
        is_probe: bool,
        generation: u64,
    ) -> bool {
        let is_refused = matches!(
            err,
            Error::Credential {
                reason: UpstreamReason::CredentialInvalid,
                ..
            }
        );
        let Some(account) = account.filter(|_| is_refused && !is_probe) else {
            return false;
        };
        let cause = UnusableCause::Revoked;
        let outcome = self.mark_credential_unusable(account, cause, Some(generation));
        if outcome == MarkOutcome::Stale {
            tracing::debug!(
                account = %sanitize_for_log(account),
                cause = cause.as_str(),
                "seat refresh token refused before a reload reset the seat; not marking",
            );
        }
        outcome.applied()
    }

    /// Settle a success through the model slot keyed by `state_key` on
    /// `account` for the attempt admitted through `guard`: record the breaker
    /// success when `record_breaker` is set, and lift the account's park when
    /// the admission's generation is still current, since a success proves the
    /// credential it was admitted under. One critical section over both locks,
    /// in the module's lock order, so a concurrent rejection cannot park
    /// between the two and then be lifted by a success that preceded it.
    ///
    /// The breaker success applies only under the guard's admission epoch.
    /// Returns the breaker epoch the attempt holds afterwards, read in the
    /// same critical section, for the settlements still to come (a committed
    /// stream's tail).
    pub(super) fn settle_seat_success(
        &self,
        state_key: &str,
        account: Option<&str>,
        record_breaker: bool,
        guard: &ProbeSlotGuard,
    ) -> u64 {
        self.settle_seat_success_in_generation(
            state_key,
            account,
            record_breaker,
            guard.breaker_epoch(),
            guard.credential_generation(),
        )
    }

    /// [`Self::settle_seat_success`] for an attempt admitted under credential
    /// `generation`, settling the breaker as the owner of its current epoch.
    /// Test seam for a success held across a reload.
    #[cfg(any(test, feature = "test-utils"))]
    #[doc(hidden)]
    pub fn settle_seat_success_for_tests(
        &self,
        state_key: &str,
        record_breaker: bool,
        generation: u64,
    ) {
        let account = self.account_for_state_key(state_key);
        let epoch = self
            .state
            .get(state_key)
            .map_or(0, |state| state.lock().epoch());
        self.settle_seat_success_in_generation(
            state_key,
            account.as_deref(),
            record_breaker,
            epoch,
            generation,
        );
    }

    fn settle_seat_success_in_generation(
        &self,
        state_key: &str,
        account: Option<&str>,
        record_breaker: bool,
        breaker_epoch: u64,
        generation: u64,
    ) -> u64 {
        let (closed, held_epoch) = {
            let mut accounts = self.credential_accounts.lock();
            let mut slot = self.state.get(state_key).map(|state| state.lock());
            let settled = match slot.as_mut() {
                Some(state) if record_breaker => {
                    state.record_success_closing(Instant::now(), breaker_epoch)
                }
                _ => SuccessSettlement {
                    closed: false,
                    held_epoch: breaker_epoch,
                },
            };
            #[cfg(test)]
            run_within_success_settle_hook();
            if let Some(record) = account.and_then(|account| accounts.get_mut(account)) {
                record.clear_in_generation(generation);
            }
            (settled.closed, settled.held_epoch)
        };
        if closed {
            super::breaker_transition::log_closed(state_key);
        }
        held_epoch
    }
}

#[cfg(test)]
#[path = "credential_park_generation_tests.rs"]
mod credential_park_generation_tests;

#[cfg(test)]
#[path = "credential_account_park_tests.rs"]
mod credential_account_park_tests;

#[cfg(test)]
#[path = "credential_park_lift_tests.rs"]
mod credential_park_lift_tests;

#[cfg(test)]
#[path = "credential_park_slotless_tests.rs"]
mod credential_park_slotless_tests;

#[cfg(test)]
#[path = "credential_park_merge_tests.rs"]
mod merge_tests;

#[cfg(test)]
#[path = "credential_unusable_tests.rs"]
mod credential_unusable_tests;

#[cfg(test)]
#[path = "credential_refused_refresh_tests.rs"]
mod credential_refused_refresh_tests;

#[cfg(test)]
#[path = "placeholder_seat_dispatch_tests.rs"]
mod placeholder_seat_dispatch_tests;
