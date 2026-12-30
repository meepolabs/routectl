//! Token refresh with cooldown + transient-error classification.

use std::collections::BTreeSet;
use std::sync::Arc;

use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};
use tracing::Instrument as _;

use routectl_core::{AuthRecovery, Error};

use crate::oauth::file_io;
use crate::oauth::providers;
use crate::oauth::token_scope::{self, SeenToken};
use crate::oauth::types::{CredentialsFile, TokenRecord, seat_description, seat_key, unix_now};
use crate::oauth::{OAuthError, OAuthResult};

use super::issued::{IssuedToken, TokenCache};
use super::{Login, OAuthStore, sanitize_open_error};

/// What one background refresh check did for a seat. Returned by
/// [`OAuthStore::refresh_if_due`]; carries no token material.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshOutcome {
    /// The access token is not due for renewal, so it has not expired
    /// either; nothing was POSTed.
    NotDue,
    /// The seat now holds a usable record: this call refreshed it, a
    /// concurrent caller already had, or an external re-login replaced it
    /// while the refresh was in flight.
    Refreshed,
    /// The refresh failed for a reason that may clear on its own (network,
    /// any token-endpoint status other than a refused grant, an armed
    /// cooldown, a degraded store). The seat stays usable until its access
    /// token actually expires.
    Transient {
        /// True when the stored access token has expired (wall clock).
        access_expired: bool,
    },
    /// The seat cannot be used again without a fresh login.
    Definitive(DefinitiveCause),
}

/// Why a seat is definitively unusable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DefinitiveCause {
    /// No record is stored for the seat (never logged in, or logged out).
    NotLoggedIn,
    /// The identity provider refused the stored refresh token.
    Revoked,
}

/// Why [`OAuthStore::force_refresh`] did not return a record.
#[derive(Debug)]
pub struct ForcedRefreshError {
    /// The error to report. It names the seat and the cause, never a
    /// command: only the caller knows the one that logs that seat in.
    pub error: Error,
    /// `Some` when only a fresh login of the seat cures the failure.
    pub relogin: Option<DefinitiveCause>,
}

impl OAuthStore {
    /// Base cooldown after the first transient refresh failure, in
    /// seconds. Each further consecutive failure doubles the window
    /// (`5 << (consecutive - 1)`) up to `COOLDOWN_CAP_SECS`.
    const COOLDOWN_BASE_SECS: u64 = 5;

    /// Maximum per-seat cooldown window, in seconds. Caps the
    /// exponential backoff so a long outage settles at one probe per
    /// minute rather than growing unbounded.
    const COOLDOWN_CAP_SECS: u64 = 60;

    /// Force a refresh for one seat of `provider`, regardless of expiry.
    /// Used by `routectl refresh <provider> [--label <name>]`. `label`
    /// `None` targets the default (unlabeled) seat -- the bare provider
    /// name -- exactly as before; `Some(label)` targets the labeled seat
    /// `provider#label`. Goes through the per-seat single-flight gate so a
    /// 401 storm collapses to one token-endpoint POST. Returns the
    /// freshly-persisted `TokenRecord` so the CLI can report the new
    /// expiry.
    pub async fn force_refresh(
        &self,
        provider: &str,
        label: Option<&str>,
    ) -> std::result::Result<TokenRecord, ForcedRefreshError> {
        // The explicit CLI `routectl refresh` is the operator escape
        // hatch: it BYPASSES the cooldown check (an operator asking for a
        // refresh during an outage must not be told "temporarily
        // unavailable") but still records the outcome, so a transient
        // failure it hits arms the cooldown for the request-time paths.
        let seat = seat_key(provider, label);
        self.renew_for_operator(provider, &seat)
            .await
            .map(|(record, _)| record)
            .map_err(|failure| ForcedRefreshError {
                relogin: failure.relogin_cause(),
                error: failure.into_error(provider, &seat),
            })
    }

    /// Refresh one seat of `provider` if its access token is due for renewal
    /// ([`TokenRecord::is_due`]), and report what happened.
    /// `label` `None` targets the default seat. Goes through the same
    /// per-seat single-flight gate and transient-failure cooldown as a
    /// request-time refresh, so a background caller and live traffic never
    /// POST the same seat twice. A token that is not due returns
    /// [`RefreshOutcome::NotDue`] without touching the network.
    ///
    /// An unknown `provider` is checked first and reads as not logged in:
    /// it returns [`DefinitiveCause::NotLoggedIn`] without reading the
    /// store or calling a refresh flow. Otherwise only a refused refresh
    /// token and a missing seat are [`RefreshOutcome::Definitive`]. Every
    /// other failure is [`RefreshOutcome::Transient`], including a degraded
    /// store (its cause clears on the next successful reload); a degraded
    /// store has no readable record, so it reports `access_expired: false`.
    pub async fn refresh_if_due(&self, provider: &str, label: Option<&str>) -> RefreshOutcome {
        if providers::lookup(provider).is_err() {
            return RefreshOutcome::Definitive(DefinitiveCause::NotLoggedIn);
        }
        let seat = seat_key(provider, label);
        let (current, token) = match self.read_login(&seat).await {
            Ok(login) => login,
            Err(err) => return classify_refresh_failure(&err, false),
        };
        if !current.is_due(unix_now()) {
            return RefreshOutcome::NotDue;
        }
        match self
            .renew_due(provider, &seat, &SeenToken::now(&token))
            .await
        {
            Ok(_) => RefreshOutcome::Refreshed,
            Err(failure) => {
                let access_expired = current.is_expired(unix_now());
                failure.outcome(access_expired)
            }
        }
    }

    /// Re-read the on-disk credentials file and overwrite the in-memory
    /// cache from it. Used by the file-watch / SIGHUP coordinator to
    /// pick up tokens minted by a sibling `routectl login` (or any
    /// editor / external writer) without a daemon restart.
    ///
    /// Returns the seat keys whose stored record the reload added, removed
    /// or changed, compared against the cache it replaced. A seat this
    /// process refreshed itself is already in the cache with the value it
    /// persisted, so the reload its own write triggers reports no change for
    /// it. A record already taken from the file ahead of the reload is reported
    /// by the first reload after it. Only key strings are returned; no token
    /// material.
    ///
    /// Disk-first ordering invariant (matches `write_record`): the
    /// in-memory cache is only overwritten after a successful disk
    /// read. A parse error or IO failure leaves the existing cache
    /// untouched, so a corrupt mid-write file (or a transiently
    /// missing parent dir during a rename) does not destroy the
    /// previously-loaded credentials.
    ///
    /// Concurrency: the cache write guard is taken BEFORE the disk read
    /// and held until the swap. A refresh commits under that same guard,
    /// so it lands either before the read (and the read sees it on disk)
    /// or after the swap; a snapshot read before a refresh commit can
    /// never replace the rotated record in the cache. The read takes no
    /// advisory flock, so holding the guard across it keeps the one lock
    /// order every mutation uses (cache guard, then flock).
    pub async fn reload_from_disk(&self) -> OAuthResult<BTreeSet<String>> {
        let mut guard = self.inner.file.write().await;
        let cf = file_io::load(&self.inner.path).await?;
        #[cfg(test)]
        if let Some(gate) = &self.inner.reload_read_gate {
            gate.park().await;
        }
        let mut changed = changed_seats(&guard, &cf);
        let adopted = std::mem::take(
            &mut *self
                .inner
                .adopted_seats
                .lock()
                .expect("adopted_seats mutex poisoned"),
        );
        self.cache_file(&mut guard, cf);
        for seat in &adopted {
            if let Some((_, token)) = guard.login(seat) {
                token.note_reload();
            }
        }
        changed.extend(adopted);
        // A successful load clears any degrade marker: the file is
        // readable again, so the next request resolves normally instead of
        // surfacing the stale cause. This is the ENTIRE recovery mechanism
        // for a degraded store -- the arm stays `Some`, the file-watch
        // reload fires this on an operator fix, and the store is live again
        // without a restart. A FAILED load returns early above and leaves
        // both the cache and this marker untouched (stays degraded).
        *self
            .inner
            .load_error
            .write()
            .expect("load_error lock poisoned") = None;
        // Bumped under the write guard so a reader holding the read guard
        // sees a counter that matches the cache it reads.
        self.inner
            .reload_gen
            .fetch_add(1, std::sync::atomic::Ordering::Release);
        // Reset trigger: clear the WHOLE cooldown map. A reload is the
        // file-watch recovery escape hatch (an operator may have fixed
        // a revoked credential out-of-band); a stale per-seat cooldown
        // must never mask that recovery, so every seat gets a clean slate.
        self.inner
            .refresh_cooldowns
            .lock()
            .expect("refresh_cooldowns mutex poisoned")
            .clear();
        Ok(changed)
    }

    /// Cooldown clock. Production reads the wall clock via `unix_now()`;
    /// tests may pin it through the `now_override` seam so backoff-window
    /// expiry is exercised deterministically without sleeping.
    pub(super) fn now(&self) -> u64 {
        #[cfg(any(test, feature = "test-utils"))]
        if let Some(pinned) = self.pinned_now() {
            return pinned;
        }
        unix_now()
    }

    /// Test seam: snapshot a seat's cooldown as
    /// `(consecutive, next_allowed_unix, suppressed)`, or `None` when the
    /// seat has no active cooldown entry.
    #[cfg(test)]
    fn cooldown_snapshot(&self, seat: &str) -> Option<(u32, u64, u64)> {
        self.inner
            .refresh_cooldowns
            .lock()
            .expect("refresh_cooldowns mutex poisoned")
            .get(seat)
            .map(|c| (c.consecutive, c.next_allowed_unix, c.suppressed))
    }

    /// If `seat` is inside an active cooldown window, bump its suppressed
    /// counter and return the coarse remaining seconds; otherwise return
    /// `None` (the caller proceeds to the network POST). A stale entry
    /// whose window has already elapsed is left in place -- the next
    /// transient failure re-arms it, a success clears it.
    fn cooldown_remaining(&self, seat: &str) -> Option<u64> {
        let now = self.now();
        let mut map = self
            .inner
            .refresh_cooldowns
            .lock()
            .expect("refresh_cooldowns mutex poisoned");
        let cd = map.get_mut(seat)?;
        if now < cd.next_allowed_unix {
            cd.suppressed = cd.suppressed.saturating_add(1);
            Some(cd.next_allowed_unix.saturating_sub(now))
        } else {
            None
        }
    }

    /// Record a transient refresh failure for `seat`: bump the
    /// consecutive count, extend the exponential backoff window, and emit
    /// the entry/extension WARN exactly once (never per suppressed
    /// attempt). Only called for failures the transient classifier
    /// accepts; `RefreshExpired` and hard 4xx never reach here.
    fn record_transient_failure(&self, provider: &str, seat: &str, err: &OAuthError) {
        let now = self.now();
        let reason = cooldown_reason(err);
        let failure_class = refresh_failure_class(err);
        let mut map = self
            .inner
            .refresh_cooldowns
            .lock()
            .expect("refresh_cooldowns mutex poisoned");
        let cd = map.entry(seat.to_string()).or_default();
        cd.consecutive = cd.consecutive.saturating_add(1);
        // `5 << (consecutive - 1)` capped at 60: 5, 10, 20, 40, then 60.
        // The branch (rather than a raw shift) keeps the exponent from
        // overflowing the shift width once `consecutive` grows large
        // during a prolonged outage.
        let cooldown_secs = if cd.consecutive >= 5 {
            Self::COOLDOWN_CAP_SECS
        } else {
            Self::COOLDOWN_BASE_SECS << (cd.consecutive - 1)
        };
        cd.next_allowed_unix = now.saturating_add(cooldown_secs);
        cd.last_error = reason;
        tracing::warn!(
            provider = %provider,
            seat = %seat,
            failure_class = failure_class,
            consecutive_failures = cd.consecutive,
            cooldown_ms = cooldown_secs.saturating_mul(1000),
            reason = %cd.last_error,
            "oauth_refresh_cooldown_entered"
        );
    }

    /// Clear `seat`'s cooldown after a successful refresh and, if one was
    /// active, emit the recovery INFO with the accumulated suppressed
    /// count. No-op (and silent) when the seat had no cooldown.
    fn clear_cooldown_on_success(&self, provider: &str, seat: &str) {
        let prev = self
            .inner
            .refresh_cooldowns
            .lock()
            .expect("refresh_cooldowns mutex poisoned")
            .remove(seat);
        if let Some(cd) = prev {
            tracing::info!(
                provider = %provider,
                seat = %seat,
                consecutive_failures = cd.consecutive,
                suppressed_attempts = cd.suppressed,
                "oauth_refresh_recovered"
            );
        }
    }

    /// Drop `seat`'s cooldown without logging. Used by the login/logout
    /// reset triggers, where the seat's credential state changed out from
    /// under any in-flight cooldown.
    pub(crate) fn clear_cooldown(&self, seat: &str) {
        self.inner
            .refresh_cooldowns
            .lock()
            .expect("refresh_cooldowns mutex poisoned")
            .remove(seat);
    }

    /// The lock of `seat`'s refreshes. Whoever holds it is the only one that
    /// renews the login or takes a newer one from the file after a rejection,
    /// so a caller that waited for it reads the login again and finds what
    /// was done meanwhile. Distinct seats take distinct locks. It is taken
    /// before the cache guard and the file lock.
    async fn lock_refresh(&self, seat: &str) -> OwnedMutexGuard<()> {
        // The map's critical section is CPU-only and never crosses an await,
        // so a sync mutex is the right primitive here.
        let lock = {
            let mut locks = self
                .inner
                .refresh_locks
                .lock()
                .expect("refresh_locks mutex poisoned");
            locks
                .entry(seat.to_string())
                .or_insert_with(|| Arc::new(AsyncMutex::new(())))
                .clone()
        };
        lock.lock_owned().await
    }

    /// `seat`'s login, renewed if its token is due. `seen` is the token as the
    /// caller read it before this call.
    pub(super) async fn renew_due(
        &self,
        provider: &str,
        seat: &str,
        seen: &SeenToken,
    ) -> Result<Login, RefreshFailure> {
        let turn = self.lock_refresh(seat).await;
        let mut login = self.read_login(seat).await.map_err(RefreshFailure::Store)?;
        if seen.was_refused_since(&login.1) {
            self.take_newer_login(seat, false).await;
            login = self.read_login(seat).await.map_err(RefreshFailure::Store)?;
            if seen.was_refused_since(&login.1) {
                return Err(refused(seat));
            }
        }
        if !login.0.is_due(unix_now()) {
            return Ok(login);
        }
        self.renew(turn, provider, seat, login, RenewalCause::Due)
            .await
    }

    /// `seat`'s login renewed whatever its expiry, unless another caller
    /// replaced its token while this one waited for its turn.
    async fn renew_for_operator(
        &self,
        provider: &str,
        seat: &str,
    ) -> Result<Login, RefreshFailure> {
        // Validate the provider id up front so an unknown id does not
        // surface as `NotLoggedIn` (which is misleading).
        providers::lookup(provider).map_err(RefreshFailure::Store)?;
        let (_, seen) = self.read_login(seat).await.map_err(RefreshFailure::Store)?;
        let turn = self.lock_refresh(seat).await;
        let login = self.read_login(seat).await.map_err(RefreshFailure::Store)?;
        if seen.is_replaced() {
            return Ok(login);
        }
        self.renew(turn, provider, seat, login, RenewalCause::Operator)
            .await
    }

    /// Answer the rejection of the token the calling request was given for
    /// `seat`, or of the current one for a caller with no request.
    ///
    /// - A token already replaced costs nothing: a retry carries the current
    ///   one.
    /// - Another token in the credentials file is taken next: another process
    ///   that shares the login renewed it.
    /// - A token on trial is not renewed; the rejection stands.
    /// - Otherwise the login is renewed. One without a refresh token is not,
    ///   when the rejection `is_named` as being about the credential.
    ///
    /// The new token is on trial in the second case, until the reload that
    /// reports it at the latest, and in the last.
    pub(super) async fn recover_rejected(
        &self,
        provider: &str,
        seat: &str,
        is_named: bool,
    ) -> Result<AuthRecovery, RefreshFailure> {
        providers::lookup(provider).map_err(RefreshFailure::Store)?;
        let (_, current) = self.read_login(seat).await.map_err(RefreshFailure::Store)?;
        let rejected = token_scope::given(seat).unwrap_or_else(|| SeenToken::now(&current));
        let turn = self.lock_refresh(seat).await;
        if !rejected.token.is_replaced() {
            self.take_newer_login(seat, true).await;
        }
        let login = self.read_login(seat).await.map_err(RefreshFailure::Store)?;
        if rejected.token.is_replaced() {
            return Ok(AuthRecovery::Renewed);
        }
        let (record, token) = &login;
        if token.is_on_trial(self.now()) || (is_named && !record.has_refresh_token()) {
            return Ok(AuthRecovery::NotRenewable);
        }
        if rejected.was_refused_since(token) {
            return Err(refused(seat));
        }
        self.renew(turn, provider, seat, login, RenewalCause::Rejected)
            .await
            .map(|_| AuthRecovery::Renewed)
    }

    /// Take `seat`'s record from the credentials file into the cache when its
    /// access or refresh token is not the cached one. Another access token is
    /// on trial if `starts_trial`; the same one stays as it was. A refresh
    /// token beside the same access token is left to the reload when the
    /// cached login has none, because a login without a refresh token is not
    /// renewed on a rejection that names it. A file that cannot be read offers
    /// none.
    ///
    /// A renewal saves and caches under one cache guard, so what this finds
    /// under that guard is never a renewal of this store still on its way
    /// into the cache.
    async fn take_newer_login(&self, seat: &str, starts_trial: bool) {
        let mut cache = self.inner.file.write().await;
        let stored = match file_io::load(&self.inner.path).await {
            Ok(file) => file.get(seat).cloned(),
            Err(err) => {
                tracing::warn!(
                    cause = %sanitize_open_error(&err),
                    "could not re-read the credentials file after a rejected login"
                );
                None
            }
        };
        let (Some(stored), Some(cached)) = (stored, cache.get(seat)) else {
            return;
        };
        let is_other_access = cached.access_token != stored.access_token;
        let is_other_refresh =
            cached.has_refresh_token() && cached.refresh_token != stored.refresh_token;
        if !is_other_access && !is_other_refresh {
            return;
        }
        self.adopt(&mut cache, seat, stored, starts_trial);
    }

    /// Cache `record`, which the file holds for `seat`, and have the next
    /// reload report the seat as changed. If `starts_trial`, its access token
    /// is on trial until that reload, unless it is the cached one: its reload
    /// may have run already.
    fn adopt(&self, cache: &mut TokenCache, seat: &str, record: TokenRecord, starts_trial: bool) {
        let is_other_access = cache
            .get(seat)
            .is_none_or(|cached| cached.access_token != record.access_token);
        self.cache_login(cache, seat, record);
        if starts_trial
            && is_other_access
            && let Some((_, token)) = cache.login(seat)
        {
            token.start_trial(self.now(), true);
        }
        self.inner
            .adopted_seats
            .lock()
            .expect("adopted_seats mutex poisoned")
            .insert(seat.to_string());
    }

    /// Renew `login`, the login of `seat` as read under its refresh lock,
    /// which is `turn`. The one place that calls a token endpoint for a stored
    /// login.
    ///
    /// A caller dropped before the call starts nothing. From the call on the
    /// renewal runs on a task of its own that holds the lock, because the
    /// endpoint may accept a refresh token only once: dropping the caller ends
    /// its wait and nothing else.
    async fn renew(
        &self,
        turn: OwnedMutexGuard<()>,
        provider: &str,
        seat: &str,
        login: Login,
        cause: RenewalCause,
    ) -> Result<Login, RefreshFailure> {
        // Cooldown gate: sits after every caller's re-read under the lock, so
        // a concurrent successful refresh (which cleared the seat's cooldown)
        // wins over a stale cooldown. During a transient IdP outage this
        // fails fast without a POST until the exponential window elapses. The
        // operator's refresh skips the check but still records outcomes.
        //
        // Accepted bounded delay: if the credential has since expired
        // terminally, the armed transient cooldown still short-circuits
        // here, so the failure reads as "temporarily unavailable" until the
        // window (capped at COOLDOWN_CAP_SECS) elapses and the next attempt
        // discovers the terminal state. The operator's refresh is the escape
        // hatch that surfaces the terminal state immediately.
        if !matches!(cause, RenewalCause::Operator)
            && let Some(remaining) = self.cooldown_remaining(seat)
        {
            return Err(RefreshFailure::Cooldown { remaining });
        }
        if !token_scope::spend_call(seat) {
            return Err(RefreshFailure::CallSpent);
        }
        let (store, provider, seat) = (self.clone(), provider.to_string(), seat.to_string());
        let call = async move {
            let outcome = store.call_and_commit(&provider, &seat, login, cause).await;
            (outcome, turn)
        };
        match tokio::spawn(call.in_current_span()).await {
            // The lock comes back with the outcome, so a caller that is still
            // there acts on it before the next one on the lock runs.
            Ok((outcome, _turn)) => outcome,
            // The join error quotes a panic's message, so it is not passed on.
            Err(_) => Err(RefreshFailure::Store(OAuthError::Internal(
                "the token refresh was interrupted".into(),
            ))),
        }
    }

    /// Make the token call for `login` and persist what it brings.
    async fn call_and_commit(
        &self,
        provider: &str,
        seat: &str,
        login: Login,
        cause: RenewalCause,
    ) -> Result<Login, RefreshFailure> {
        // Inspect the `OAuthError` variant BEFORE the blanket
        // `Error::StoredLogin` wrap so a transient failure (network / 5xx /
        // malformed body) arms the per-seat cooldown, while a terminal
        // `RefreshExpired` stays entirely outside the cooldown mechanism
        // (never enters it, never suppressed by it -- re-login semantics
        // preserved).
        let flow = self.resolve_flow(provider).map_err(RefreshFailure::Store)?;
        let (spent, spent_token) = login;
        let refreshed = match flow
            .refresh_token(self.http(), spent.refresh_token.expose())
            .await
        {
            Ok(record) => record,
            Err(err) => {
                if is_transient_refresh_error(&err) {
                    self.record_transient_failure(provider, seat, &err);
                }
                if matches!(
                    classify_refresh_failure(&err, false),
                    RefreshOutcome::Definitive(_)
                ) {
                    self.note_refusal(seat, &spent, &spent_token).await;
                }
                return Err(RefreshFailure::Flow(err));
            }
        };
        // Renewing a token that never proved itself proves nothing either.
        let starts_trial = matches!(cause, RenewalCause::Rejected) || spent_token.is_unproven();
        // The endpoint may accept the spent refresh token no more, so a file that
        // another process keeps locked is waited for, not given up. Each attempt
        // releases the cache in between and compares the grant anew.
        let mut is_waiting = false;
        let saved = loop {
            let attempt = self
                .commit_refresh(provider, seat, &spent, refreshed.clone(), starts_trial)
                .await;
            if !matches!(attempt, Err(RefreshFailure::Store(OAuthError::Locked))) {
                break attempt;
            }
            if !std::mem::replace(&mut is_waiting, true) {
                tracing::warn!(
                    provider = %provider,
                    seat = %seat,
                    "renewed login is waiting to be saved; the credentials file is locked by \
                     another routectl process"
                );
            }
        };
        if let Err(RefreshFailure::Store(err)) = &saved {
            warn_of_failed_save(provider, seat, err);
        }
        saved
    }

    /// Have the callers that already hold `token` take the refusal of its
    /// renewal as their own, unless the login has got another refresh token
    /// than the one in `spent` meanwhile.
    async fn note_refusal(&self, seat: &str, spent: &TokenRecord, token: &IssuedToken) {
        let cache = self.inner.file.read().await;
        if cache
            .get(seat)
            .is_some_and(|record| record.refresh_token == spent.refresh_token)
        {
            token.note_refusal();
        }
    }

    /// Persist `refreshed` for `seat` if the seat still holds the grant
    /// `spent` was read from, and return the login the caller should use, on
    /// trial if `starts_trial`.
    ///
    /// The check runs on the disk-fresh file under the cross-process
    /// advisory lock, so it sees every reload, login, logout and metadata
    /// write that landed while the POST was in flight, from this process
    /// or another. Only a different grant for the seat (a new login) or
    /// no record (a logout) wins over the rotation. On a write, the
    /// locally kept fields come from the disk record, so a concurrent
    /// metadata update survives too. Only this seat changes in the cache,
    /// so a sibling seat's external change stays visible to the next
    /// `reload_from_disk`; a new login that won is reported by it as well.
    /// A degraded store never commits over a file it could not read
    /// (belt-and-braces: every refresh enters through `read_login`, which
    /// already refuses a degraded store).
    async fn commit_refresh(
        &self,
        provider: &str,
        seat: &str,
        spent: &TokenRecord,
        refreshed: TokenRecord,
        starts_trial: bool,
    ) -> Result<Login, RefreshFailure> {
        let mut cache = self.inner.file.write().await;
        if let Some(cause) = self.load_error_cause() {
            return Err(RefreshFailure::Store(OAuthError::Degraded(cause)));
        }
        let (seat_owned, spent) = (seat.to_string(), spent.clone());
        let (_, outcome) = self
            .update_file(move |cf| match cf.get(&seat_owned) {
                Some(disk) if same_grant(disk, &spent) => {
                    let merged = with_local_fields(refreshed, disk);
                    cf.upsert(&seat_owned, merged.clone());
                    file_io::Mutation {
                        directive: file_io::WriteDirective::Write,
                        report: RefreshCommit::Written(Box::new(merged)),
                    }
                }
                Some(disk) => file_io::Mutation {
                    directive: file_io::WriteDirective::Skip,
                    report: RefreshCommit::Superseded(Box::new(disk.clone())),
                },
                None => file_io::Mutation {
                    directive: file_io::WriteDirective::Skip,
                    report: RefreshCommit::Absent,
                },
            })
            .await
            .map_err(RefreshFailure::Store)?;
        let absent = || RefreshFailure::Store(OAuthError::NotLoggedIn(seat.to_string()));
        match outcome {
            RefreshCommit::Absent => return Err(absent()),
            // The cooldown goes before the cache changes, which would clear
            // it without the recovery line.
            RefreshCommit::Written(merged) => {
                self.clear_cooldown_on_success(provider, seat);
                self.cache_login(&mut cache, seat, *merged);
                if starts_trial && let Some((_, token)) = cache.login(seat) {
                    token.start_trial(self.now(), false);
                }
            }
            RefreshCommit::Superseded(disk) => {
                self.clear_cooldown_on_success(provider, seat);
                self.adopt(&mut cache, seat, *disk, starts_trial);
            }
        }
        cache.login(seat).ok_or_else(absent)
    }

    /// Resolve the `OAuthFlow` for `provider`. Production lookup goes
    /// through the static registry in `providers::lookup`. The
    /// test seam branch lets tests inject a scripted or counting fake.
    fn resolve_flow(&self, provider: &str) -> OAuthResult<&dyn providers::OAuthFlow> {
        #[cfg(any(test, feature = "test-utils"))]
        if let Some(f) = &self.inner.refresh_flow {
            return Ok(f.as_ref());
        }
        let flow: &'static dyn providers::OAuthFlow = providers::lookup(provider)?;
        Ok(flow)
    }
}

/// Why a login is renewed.
#[derive(Clone, Copy)]
enum RenewalCause {
    /// Its token is due.
    Due,
    /// An upstream rejected its token.
    Rejected,
    /// `routectl refresh` asked for it.
    Operator,
}

/// Why a login was not renewed, before flattening.
pub(super) enum RefreshFailure {
    /// The store could not read, resolve or commit the seat.
    Store(OAuthError),
    /// The provider's token endpoint refused or failed the refresh POST.
    Flow(OAuthError),
    /// The seat's transient-failure cooldown suppressed the POST.
    Cooldown {
        /// Coarse seconds until the cooldown window elapses.
        remaining: u64,
    },
    /// The calling request has made its one token call for the login. The
    /// next request can make its own.
    CallSpent,
}

impl RefreshFailure {
    /// The `Error` request-time callers see.
    pub(super) fn into_error(self, provider: &str, seat: &str) -> Error {
        match self {
            Self::Store(err) => Error::from(err),
            Self::Flow(err) => refresh_failure_error(seat, err),
            Self::Cooldown { remaining } => refresh_unavailable(provider, remaining),
            Self::CallSpent => refresh_unavailable(provider, 1),
        }
    }

    const fn outcome(&self, access_expired: bool) -> RefreshOutcome {
        match self {
            Self::Store(err) | Self::Flow(err) => classify_refresh_failure(err, access_expired),
            Self::Cooldown { .. } | Self::CallSpent => RefreshOutcome::Transient { access_expired },
        }
    }

    /// The cause when only a fresh login of the seat cures this failure.
    const fn relogin_cause(&self) -> Option<DefinitiveCause> {
        match self.outcome(false) {
            RefreshOutcome::Definitive(cause) => Some(cause),
            _ => None,
        }
    }
}

/// Say that the new token of `seat` is gone, since nobody may be left to report
/// `err`. A logout that came first is no failure. The text of `err` can name
/// the home directory and stays out.
fn warn_of_failed_save(provider: &str, seat: &str, err: &OAuthError) {
    if matches!(err, OAuthError::NotLoggedIn(_) | OAuthError::Degraded(_)) {
        return;
    }
    tracing::warn!(
        provider = %provider,
        seat = %seat,
        "renewed login could not be saved; its new token is dropped"
    );
}

/// The refusal of `seat`'s renewal, for a caller that did not make the call.
fn refused(seat: &str) -> RefreshFailure {
    RefreshFailure::Flow(OAuthError::RefreshExpired(seat.to_string()))
}

fn refresh_unavailable(provider: &str, retry_after_secs: u64) -> Error {
    Error::StoredLogin(format!(
        "oauth refresh temporarily unavailable for {provider}; \
         retry after ~{retry_after_secs}s"
    ))
}

/// The background-refresh outcome for a failed refresh. Only exact
/// evidence that the seat is dead is definitive: the identity provider
/// refusing the grant, or no stored record. Every token-endpoint status
/// short of a refused grant (any 4xx or 5xx), network failures and a
/// degraded store may clear without a re-login.
const fn classify_refresh_failure(err: &OAuthError, access_expired: bool) -> RefreshOutcome {
    match err {
        OAuthError::RefreshExpired(_) => RefreshOutcome::Definitive(DefinitiveCause::Revoked),
        OAuthError::NotLoggedIn(_) => RefreshOutcome::Definitive(DefinitiveCause::NotLoggedIn),
        _ => RefreshOutcome::Transient { access_expired },
    }
}

/// What the refresh commit found for its seat on the disk-fresh state.
enum RefreshCommit {
    /// The seat still held the spent grant; this merged record was written.
    Written(Box<TokenRecord>),
    /// The seat holds a different grant (a new login); nothing was written.
    Superseded(Box<TokenRecord>),
    /// The seat is gone from disk (logged out); nothing was written.
    Absent,
}

/// Classify an OAuth refresh failure as transient (cooldown-eligible)
/// versus terminal. This is a narrow local read of the existing
/// `OAuthError` shape -- deliberately NOT a provider-wide typed-error
/// redesign.
///
/// - `Network` -> transient (connection reset, DNS, TLS mid-outage).
/// - `TokenEndpoint` -> parse a leading HTTP status from the message
///   (`"429 https://..."`): `429` and `5xx` are transient; `400`/`401`/
///   `403` are terminal (bad request / dead grant). A message with no
///   parseable leading status (a malformed-body / UTF-8 error) is
///   treated as transient -- during an outage a load balancer commonly
///   returns junk bodies, and damping those is the safe direction.
/// - Everything else (notably `RefreshExpired`) -> terminal: never
///   enters the cooldown.
fn is_transient_refresh_error(err: &OAuthError) -> bool {
    match err {
        OAuthError::Network(_) => true,
        OAuthError::TokenEndpoint(msg) => match leading_http_status(msg) {
            Some(status) => status == 429 || (500..=599).contains(&status),
            None => true,
        },
        _ => false,
    }
}

/// The error a failed refresh of `seat` surfaces. Only `RefreshExpired` (the
/// identity provider refused the grant itself) is exact evidence the
/// credential is dead, so only it carries a reason; every other failure
/// stays an `Error::StoredLogin`, which never parks the seat. The text names
/// the seat and no rerun: the store cannot know the command that would log
/// that seat in again.
fn refresh_failure_error(seat: &str, err: OAuthError) -> Error {
    match err {
        OAuthError::RefreshExpired(_) => Error::Credential {
            detail: format!(
                "oauth refresh failed: {}",
                OAuthError::RefreshExpired(seat.to_string())
            ),
            reason: routectl_core::UpstreamReason::CredentialInvalid,
            parked_until_ms: None,
        },
        err => Error::StoredLogin(format!(
            "oauth refresh failed for {}: {err}",
            seat_description(seat)
        )),
    }
}

/// Parse a leading HTTP status code from a `TokenEndpoint` message. The
/// Anthropic/antigravity flows format these as `"{status} {url}"`, so
/// the code is the first whitespace-delimited token. Returns `None` when
/// the leading token is not a plausible status (any non-status message).
fn leading_http_status(msg: &str) -> Option<u16> {
    msg.split_whitespace()
        .next()?
        .parse::<u16>()
        .ok()
        .filter(|s| (100..=599).contains(s))
}

/// Coarse failure-class label for the cooldown observability fields.
const fn refresh_failure_class(err: &OAuthError) -> &'static str {
    match err {
        OAuthError::Network(_) => "network",
        OAuthError::TokenEndpoint(_) => "token_endpoint",
        OAuthError::RefreshExpired(_) => "refresh_expired",
        _ => "other",
    }
}

/// Class-only cooldown failure reason for the retained `last_error` and
/// the observability log field. Provider refresh errors format as
/// `"{status} {url}"` (the token-endpoint URL is vendor infrastructure,
/// not a secret, but the log-hygiene posture is class-only), so this
/// derives a bounded label from the coarse failure class plus the leading
/// HTTP status and drops the URL entirely: `"token_endpoint 503"`,
/// `"network"`. The output is a small fixed vocabulary, so no length cap
/// or control-char stripping is needed.
fn cooldown_reason(err: &OAuthError) -> String {
    match err {
        OAuthError::TokenEndpoint(msg) => match leading_http_status(msg) {
            Some(status) => format!("token_endpoint {status}"),
            None => "token_endpoint".to_string(),
        },
        other => refresh_failure_class(other).to_string(),
    }
}

/// True when `a` and `b` carry the same grant from the token endpoint,
/// whatever their locally kept fields hold. Destructured field by field so
/// a new `TokenRecord` field has to be sorted into one side or the other.
fn same_grant(a: &TokenRecord, b: &TokenRecord) -> bool {
    let TokenRecord {
        access_token,
        refresh_token,
        token_type,
        expires_at_unix,
        scopes,
        account,
        obtained_at_unix,
        session_id: _,
        cloud_project_id: _,
    } = a;
    *access_token == b.access_token
        && *refresh_token == b.refresh_token
        && *token_type == b.token_type
        && *expires_at_unix == b.expires_at_unix
        && *scopes == b.scopes
        && *account == b.account
        && *obtained_at_unix == b.obtained_at_unix
}

/// `refreshed` with each locally kept field it leaves unset taken from
/// `stored`. The token endpoint never mints a Cloud Code project id, and
/// mints a session id only at login (one stable id per credential), so a
/// refresh response carries neither and would otherwise erase them.
fn with_local_fields(refreshed: TokenRecord, stored: &TokenRecord) -> TokenRecord {
    let TokenRecord {
        session_id,
        cloud_project_id,
        ..
    } = refreshed;
    TokenRecord {
        session_id: session_id.or_else(|| stored.session_id.clone()),
        cloud_project_id: cloud_project_id.or_else(|| stored.cloud_project_id.clone()),
        ..refreshed
    }
}

/// The seat keys whose record differs between `before` and `after`: present
/// in only one of them, or present in both with different values.
fn changed_seats(before: &CredentialsFile, after: &CredentialsFile) -> BTreeSet<String> {
    before
        .providers
        .keys()
        .chain(after.providers.keys())
        .filter(|seat| before.providers.get(*seat) != after.providers.get(*seat))
        .cloned()
        .collect()
}

#[cfg(test)]
#[path = "refresh_tests.rs"]
mod refresh_tests;

#[cfg(test)]
#[path = "refresh_if_due_tests.rs"]
mod refresh_if_due_tests;

#[cfg(test)]
#[path = "refresh_race_tests.rs"]
mod refresh_race_tests;

#[cfg(test)]
#[path = "refusal_tests.rs"]
mod refusal_tests;

#[cfg(test)]
#[path = "recover_tests.rs"]
mod recover_tests;

#[cfg(test)]
#[path = "requester_left_tests.rs"]
mod requester_left_tests;
