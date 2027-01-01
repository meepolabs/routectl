//! Token refresh with cooldown + transient-error classification.

use std::collections::BTreeSet;
use std::sync::Arc;

use tokio::sync::{OwnedMutexGuard, OwnedRwLockWriteGuard};
use tracing::Instrument as _;

use routectl_core::{AuthRecovery, Error};

use crate::oauth::file_io;
use crate::oauth::providers;
use crate::oauth::token_scope::{self, SeenToken};
use crate::oauth::types::{CredentialsFile, TokenRecord, seat_description, seat_key, unix_now};
use crate::oauth::{OAuthError, OAuthResult};

use super::issued::{IssuedToken, TokenCache};
use super::renewal_failure::{RenewalFailureReason, epoch_ms_now};
use super::{LoadError, Login, OAuthStore, SeatRefresh, WaitingSave};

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
        /// True when the stored access token has expired (wall clock) and no
        /// renewed one waits to be saved.
        access_expired: bool,
    },
    /// The seat cannot be used again without a fresh login.
    Definitive(DefinitiveCause),
    /// The token is due, and its renewal was not started because the process
    /// is stopping. It says nothing about the seat.
    HeldBack,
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

/// The seats whose stored login a reload added, removed or changed.
#[derive(Debug, Default)]
pub struct ChangedLogins {
    /// Any change of the record.
    pub records: BTreeSet<String>,
    /// Those of them whose grant is another one. The others differ only in what
    /// is kept locally beside it, which no renewal depends on.
    pub grants: BTreeSet<String>,
}

/// What a reload found in the credentials file.
#[derive(Default)]
struct FileRead {
    changed: ChangedLogins,
    /// The read before it, at the open or at a reload, had failed.
    is_repaired: bool,
    /// The file holds what this store itself wrote last.
    is_own_write: bool,
}

/// Base cooldown after the first transient refresh failure, in
/// seconds. Each further consecutive failure doubles the window
/// (`5 << (consecutive - 1)`) up to `COOLDOWN_CAP_SECS`.
const COOLDOWN_BASE_SECS: u64 = 5;

/// Maximum per-seat cooldown window, in seconds. Caps the
/// exponential backoff so a long outage settles at one probe per
/// minute rather than growing unbounded.
const COOLDOWN_CAP_SECS: u64 = 60;

/// The pause after failure number `consecutive` in a row: 5, 10, 20, 40, then
/// 60 s. The branch (rather than a raw shift) keeps the exponent from
/// overflowing the shift width once `consecutive` grows large during a
/// prolonged outage.
pub(super) const fn pause_secs(consecutive: u32) -> u64 {
    if consecutive >= 5 {
        COOLDOWN_CAP_SECS
    } else {
        COOLDOWN_BASE_SECS << consecutive.saturating_sub(1)
    }
}

impl OAuthStore {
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
    /// Once the process is stopping, a token that is due returns
    /// [`RefreshOutcome::HeldBack`] without a token call, unless a client
    /// request asks that the stop still waits for.
    ///
    /// A renewed login that is not saved yet is tried to be saved first, each
    /// time: a save makes no token call.
    pub async fn refresh_if_due(&self, provider: &str, label: Option<&str>) -> RefreshOutcome {
        if providers::lookup(provider).is_err() {
            return RefreshOutcome::Definitive(DefinitiveCause::NotLoggedIn);
        }
        let seat = seat_key(provider, label);
        self.save_now(&seat).await;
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
                let access_expired = !matches!(failure, RefreshFailure::WaitsToBeSaved)
                    && current.is_expired(unix_now());
                failure.outcome(access_expired)
            }
        }
    }

    /// Re-read the on-disk credentials file and overwrite the in-memory
    /// cache from it, to pick up tokens minted by a sibling `routectl login`
    /// (or any editor / external writer) without a daemon restart. The daemon
    /// calls it on a SIGHUP, and [`Self::reload_after_file_event`] when the
    /// file changed.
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
    ///
    /// Ends the refresh pause of every login: this reload is the recovery
    /// escape hatch (an operator may have fixed a revoked credential
    /// out-of-band), and a stale pause must never mask that recovery.
    pub async fn reload_from_disk(&self) -> OAuthResult<BTreeSet<String>> {
        let no_logins = Some(CredentialsFile::empty());
        let (_cache, read) = self.load_from_disk(no_logins).await?;
        self.end_refresh_pauses();
        self.inner.unsaved.end_pause();
        Ok(read.changed.records)
    }

    /// [`Self::reload_from_disk`] for a change of the file, which can be this
    /// store's own save: that one ends no refresh pause.
    pub async fn reload_after_file_event(&self) -> OAuthResult<BTreeSet<String>> {
        let no_logins = Some(CredentialsFile::empty());
        let (_cache, read) = self.load_from_disk(no_logins).await?;
        // In this order: a repaired file ends every pause, whoever wrote it
        // last; this store's own last write ends none; anything else ends all.
        // Repaired means that a read had failed before, at the open or at a
        // reload. A file that only a save could not read counts as unharmed.
        if read.is_repaired || !read.is_own_write {
            self.end_refresh_pauses();
        }
        self.inner.unsaved.end_pause();
        Ok(read.changed.records)
    }

    fn end_refresh_pauses(&self) {
        self.inner
            .refresh_cooldowns
            .lock()
            .expect("refresh_cooldowns mutex poisoned")
            .clear();
    }

    /// [`Self::reload_from_disk`] for a read that no change of the file asked
    /// for: only a login whose access token it replaces or removes leaves its
    /// refresh pause, and a missing file changes nothing. A logout leaves a file
    /// without the login, so a missing one was deleted or is being replaced.
    pub async fn reload_from_disk_keeping_pauses(&self) -> OAuthResult<ChangedLogins> {
        let (_cache, read) = self.load_from_disk(None).await?;
        Ok(read.changed)
    }

    /// The read all reloads share, with `if_missing` in place of a file that
    /// does not exist. The cache guard is still held on return.
    async fn load_from_disk(
        &self,
        if_missing: Option<CredentialsFile>,
    ) -> OAuthResult<(OwnedRwLockWriteGuard<TokenCache>, FileRead)> {
        let (mut guard, file) = self
            .load_file()
            .await
            .inspect_err(|e| self.note_failed_read(e))?;
        #[cfg(test)]
        if let Some(gate) = &self.inner.reload_read_gate {
            gate.park().await;
        }
        let Some(cf) = file.or(if_missing) else {
            return Ok((guard, FileRead::default()));
        };
        let mut changed = changed_seats(&guard, &cf);
        let is_own_write = guard.note_read(changed.records.is_empty());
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
        changed.grants.extend(adopted.iter().cloned());
        changed.records.extend(adopted);
        // A successful load clears any degrade marker: the file is
        // readable again, so the next request resolves normally instead of
        // surfacing the stale cause. This is the ENTIRE recovery mechanism
        // for a degraded store -- the arm stays `Some`, the file-watch
        // reload fires this on an operator fix, and the store is live again
        // without a restart. A FAILED load returns early above and leaves
        // the cache untouched and the store degraded, for the new cause.
        *self
            .inner
            .load_error
            .write()
            .expect("load_error lock poisoned") = None;
        let last_read_error = self
            .inner
            .last_read_error
            .write()
            .expect("last_read_error lock poisoned")
            .take();
        // Bumped under the write guard so a reader holding the read guard
        // sees a counter that matches the cache it reads.
        self.inner
            .reload_gen
            .fetch_add(1, std::sync::atomic::Ordering::Release);
        let read = FileRead {
            changed,
            is_repaired: last_read_error.is_some(),
            is_own_write,
        };
        Ok((guard, read))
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

    /// Bar `seat` from the token endpoint after `err`: bump the consecutive
    /// count and extend the exponential backoff window. Only called for
    /// failures [`classify_refresh_failure`] reads as transient.
    fn extend_cooldown(&self, seat: &str, err: &OAuthError) -> CooldownStep {
        let now = self.now();
        let mut map = self
            .inner
            .refresh_cooldowns
            .lock()
            .expect("refresh_cooldowns mutex poisoned");
        let cd = map.entry(seat.to_string()).or_default();
        cd.consecutive = cd.consecutive.saturating_add(1);
        let secs = pause_secs(cd.consecutive);
        cd.next_allowed_unix = now.saturating_add(secs);
        cd.last_error = cooldown_reason(err);
        CooldownStep {
            consecutive: cd.consecutive,
            millis: secs.saturating_mul(1000),
        }
    }

    /// [`Self::extend_cooldown`] for a failed token call, with the
    /// entry/extension WARN (once per call, never per suppressed attempt).
    fn record_transient_failure(&self, provider: &str, seat: &str, err: &OAuthError) {
        let step = self.extend_cooldown(seat, err);
        tracing::warn!(
            provider = %provider,
            seat = %seat,
            failure_class = refresh_failure_class(err),
            consecutive_failures = step.consecutive,
            cooldown_ms = step.millis,
            reason = %cooldown_reason(err),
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
        self.refresh_of(seat).lock.clone().lock_owned().await
    }

    pub(super) fn refresh_of(&self, seat: &str) -> Arc<SeatRefresh> {
        // The map's critical section is CPU-only and never crosses an await,
        // so a sync mutex is the right primitive here.
        self.inner
            .refresh_locks
            .lock()
            .expect("refresh_locks mutex poisoned")
            .entry(seat.to_string())
            .or_default()
            .clone()
    }

    /// `seat`'s login, renewed if its token is due. `seen` is the token as the
    /// caller read it before this call.
    ///
    /// A renewal under way is waited for. One whose new token waits for the
    /// locked credentials file is waited for only as [`Self::beside_a_waiting_save`]
    /// says. A process that ends soon waits for it in any case: its end would
    /// lose the new token.
    pub(super) async fn renew_due(
        &self,
        provider: &str,
        seat: &str,
        seen: &SeenToken,
    ) -> Result<Login, RefreshFailure> {
        if !self.is_kept_running() {
            return self.renew_due_in_turn(provider, seat, seen).await;
        }
        tokio::select! {
            biased;
            renewed = self.renew_due_in_turn(provider, seat, seen) => renewed,
            unawaited = self.beside_a_waiting_save(seat) => unawaited,
        }
    }

    /// What a caller comes to that need not wait for a renewed token of `seat`
    /// to be saved, once one waits for that.
    ///
    /// It is the stored login when that is usable as it is: the save may have
    /// ended just now, or another login was stored. Otherwise it is
    /// [`RefreshFailure::WaitsToBeSaved`], at once while the stored token can
    /// still be sent, except for a request when that token was rejected. When
    /// it cannot be sent a request waits for the new one, and a caller with no
    /// request behind it, such as the background check or a router build, only
    /// until the save is overdue: it has other logins to look at.
    async fn beside_a_waiting_save(&self, seat: &str) -> Result<Login, RefreshFailure> {
        let is_request = token_scope::is_entered();
        let refresh = self.refresh_of(seat);
        let mut waiting_save = refresh.waiting_save.subscribe();
        loop {
            let waiting = waiting_save.borrow_and_update().clone();
            if let Some(waiting) = waiting {
                if let Ok(login) = self.read_login(seat).await {
                    let (record, token) = &login;
                    let is_rejected = token.is_rejected() && Arc::ptr_eq(&waiting.replaces, token);
                    if !is_rejected && !record.is_due(unix_now()) {
                        return Ok(login);
                    }
                    if record.outlives_a_send(unix_now()) && !(is_request && is_rejected) {
                        return Err(RefreshFailure::WaitsToBeSaved);
                    }
                }
                if waiting.is_overdue && !is_request {
                    return Err(RefreshFailure::WaitsToBeSaved);
                }
            }
            if waiting_save.changed().await.is_err() {
                std::future::pending::<()>().await;
            }
        }
    }

    async fn renew_due_in_turn(
        &self,
        provider: &str,
        seat: &str,
        seen: &SeenToken,
    ) -> Result<Login, RefreshFailure> {
        let turn = self.lock_refresh(seat).await;
        let mut login = self.read_login(seat).await.map_err(RefreshFailure::Store)?;
        if is_refused_for(seen, &login.1) {
            self.take_newer_login(seat, false).await;
            login = self.read_login(seat).await.map_err(RefreshFailure::Store)?;
            if is_refused_for(seen, &login.1) {
                return Err(self.take_refusal(seat, &login).await);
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
        self.refresh_of(seat).note_rejection(&rejected.token);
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
        if is_refused_for(&rejected, token) {
            return Err(self.take_refusal(seat, &login).await);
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
        let (mut cache, file) = match self.load_file().await {
            Ok(loaded) => loaded,
            Err(err) => {
                tracing::warn!(
                    cause = %LoadError::of(&err).text,
                    "could not re-read the credentials file after a rejected login"
                );
                return;
            }
        };
        let stored = file.and_then(|file| file.get(seat).cloned());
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
    /// reload report the seat as changed. A record that is cached already
    /// changes nothing: its reload may have run. If `starts_trial`, another
    /// access token than the cached one is on trial until that reload.
    pub(super) fn adopt(
        &self,
        cache: &mut TokenCache,
        seat: &str,
        record: TokenRecord,
        starts_trial: bool,
    ) {
        if cache.get(seat) == Some(&record) {
            return;
        }
        let is_other_access = cache
            .get(seat)
            .is_none_or(|cached| cached.access_token != record.access_token);
        self.cache_login(cache, seat, record);
        cache.note_others_change();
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
        // Ahead of the pause and the notes about it: a renewal that is held
        // back leaves no trace.
        let is_for_request = token_scope::is_entered();
        let Some(running) = self.inner.under_way.begin(seat, is_for_request) else {
            return Err(RefreshFailure::HeldBack);
        };
        // Cooldown gate: sits after every caller's re-read under the lock, so
        // a concurrent successful refresh (which cleared the seat's cooldown)
        // wins over a stale cooldown. During a transient IdP outage this
        // fails fast without a POST until the exponential window elapses. The
        // operator's refresh skips the check but still records outcomes.
        //
        // Accepted bounded delay: if the credential has since expired
        // terminally, the armed transient cooldown still short-circuits
        // here, so the failure reads as "temporarily unavailable" until the
        // window (capped at `COOLDOWN_CAP_SECS`) elapses and the next attempt
        // discovers the terminal state. The operator's refresh is the escape
        // hatch that surfaces the terminal state immediately.
        let pause = match cause {
            RenewalCause::Operator => None,
            RenewalCause::Due | RenewalCause::Rejected => self.cooldown_remaining(seat),
        };
        self.refresh_of(seat).note_attempt(pause.is_some());
        if let Some(remaining) = pause {
            return Err(RefreshFailure::Cooldown { remaining });
        }
        if !token_scope::spend_call(seat) {
            return Err(RefreshFailure::CallSpent);
        }
        let spent_token = login.1.clone();
        let (store, provider, seat) = (self.clone(), provider.to_string(), seat.to_string());
        let call = async move {
            let _running = running;
            let outcome = store.call_and_commit(&provider, &seat, login, cause).await;
            (outcome, turn)
        };
        match tokio::spawn(call.in_current_span()).await {
            // The lock comes back with the outcome, so a caller that is still
            // there acts on it before the next one on the lock runs.
            Ok((outcome, _turn)) => {
                spent_token.note_outcome_heard();
                outcome
            }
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
        let flow = self.resolve_flow(provider).map_err(RefreshFailure::Store)?;
        let (spent, spent_token) = login;
        let refreshed = match flow.refresh_token(self.http(), &spent).await {
            Ok(record) => record,
            Err(err) => {
                self.settle_failed_call(provider, seat, &spent, &spent_token, &err)
                    .await;
                return Err(RefreshFailure::Flow(err));
            }
        };
        // Renewing a token that never proved itself proves nothing either.
        let starts_trial = matches!(cause, RenewalCause::Rejected) || spent_token.is_unproven();
        // The endpoint may accept the spent refresh token no more, so a file that
        // another process keeps locked is waited for, not given up. Each attempt
        // releases the cache in between and compares the grant anew.
        let waiting = SaveWait::new(self.refresh_of(seat), &spent_token);
        let mut is_waiting = false;
        let saved = loop {
            let on_locked = waiting.on_locked();
            let attempt = self
                .commit_refresh(
                    provider,
                    seat,
                    &spent,
                    refreshed.clone(),
                    starts_trial,
                    on_locked,
                )
                .await;
            if !matches!(attempt, Err(RefreshFailure::Store(OAuthError::Locked))) {
                break attempt;
            }
            if !std::mem::replace(&mut is_waiting, true) {
                waiting.note_overdue();
                tracing::warn!(
                    provider = %provider,
                    seat = %seat,
                    "renewed login is waiting to be saved; the credentials file is locked by \
                     another routectl process"
                );
            }
        };
        match saved {
            // A logout that came first is no failure, and a store that could
            // not read its file has said so.
            Err(RefreshFailure::Store(err))
                if !matches!(err, OAuthError::NotLoggedIn(_) | OAuthError::Degraded(_)) =>
            {
                self.hold_unsaved(provider, seat, &spent, refreshed, starts_trial, err)
                    .await
            }
            saved => saved,
        }
    }

    /// Draw the consequence of a token call that failed with `err`: a passing
    /// failure pauses the seat's renewals, and a final refusal is taken by the
    /// callers that already hold `token` as their own. The refusal says
    /// nothing about a login with another refresh token than the one in
    /// `spent`; see [`is_paused_by`] for the pause. A login either one is
    /// about is noted as failing to renew.
    ///
    /// The cache guard keeps a login stored meanwhile from landing between the
    /// check and its consequence.
    async fn settle_failed_call(
        &self,
        provider: &str,
        seat: &str,
        spent: &TokenRecord,
        token: &IssuedToken,
        err: &OAuthError,
    ) {
        let cache = self.inner.file.read().await;
        let Some(held) = cache.login(seat) else {
            return;
        };
        match classify_refresh_failure(err, false) {
            RefreshOutcome::Definitive(_) if held.0.refresh_token == spent.refresh_token => {
                token.note_refusal();
            }
            RefreshOutcome::Definitive(_) => return,
            _ if is_paused_by(&held.0, spent) => self.record_transient_failure(provider, seat, err),
            _ => return,
        }
        self.refresh_of(seat)
            .note_failure(&held, RenewalFailureReason::of_call(err));
    }

    /// The refusal of the renewal of `login`, for a caller that did not make
    /// the call. A probe leaves it for the next caller, because it never sets a
    /// login aside. The login fails to renew either way, whatever it did since
    /// the call, unless other tokens were stored for it meanwhile: the cache
    /// guard keeps them from landing between the check and the note.
    async fn take_refusal(&self, seat: &str, login: &Login) -> RefreshFailure {
        let cache = self.inner.file.read().await;
        if !token_scope::is_probe() {
            login.1.take_refusal();
        }
        let is_current = |(record, token): &Login| {
            Arc::ptr_eq(token, &login.1) && record.refresh_token == login.0.refresh_token
        };
        if let Some(held) = cache.login(seat).filter(is_current) {
            self.refresh_of(seat)
                .note_failure(&held, RenewalFailureReason::Refused);
        }
        RefreshFailure::Flow(OAuthError::RefreshExpired(seat.to_string()))
    }

    /// Keep `refreshed`, which `err` kept from being saved, in the cache alone
    /// and return it, on trial if `starts_trial`. Its refresh token is the only
    /// one of the login that still works where each works once. A process that
    /// ends soon keeps it too, so that it asks for no other, and fails. Another
    /// login stored meanwhile wins, as in [`Self::commit_refresh`].
    async fn hold_unsaved(
        &self,
        provider: &str,
        seat: &str,
        spent: &TokenRecord,
        refreshed: TokenRecord,
        starts_trial: bool,
        err: OAuthError,
    ) -> Result<Login, RefreshFailure> {
        let mut cache = self.inner.file.clone().write_owned().await;
        let absent = || RefreshFailure::Store(OAuthError::NotLoggedIn(seat.to_string()));
        let held = cache.get(seat).ok_or_else(absent)?;
        let is_held_now = same_grant(held, spent);
        if is_held_now {
            let merged = with_local_fields(refreshed, held);
            self.note_unsaved(seat, spent, &merged, &err);
            self.cache_renewed(&mut cache, provider, seat, merged, starts_trial);
            if !self.is_kept_running() {
                return Err(RefreshFailure::Store(err));
            }
        }
        let login = cache.login(seat).ok_or_else(absent);
        drop(cache);
        if is_held_now {
            self.inner.unsaved.tell_held();
        }
        login
    }

    /// Cache `record`, which the token endpoint just gave for `seat`, on trial
    /// if `starts_trial`.
    fn cache_renewed(
        &self,
        cache: &mut TokenCache,
        provider: &str,
        seat: &str,
        record: TokenRecord,
        starts_trial: bool,
    ) {
        // The cooldown goes before the cache changes, which would clear it
        // without the recovery line.
        self.clear_cooldown_on_success(provider, seat);
        self.cache_login(cache, seat, record);
        self.forget_renewal_failure(seat);
        if let Some((_, token)) = cache.login(seat) {
            // The endpoint can return the pair it was asked with.
            token.forget_renewals();
            if starts_trial {
                token.start_trial(self.now(), false);
            }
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
    /// `reload_from_disk`; a new login that won is reported by it as well,
    /// unless it was cached already.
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
        on_locked: impl Fn() + Send + 'static,
    ) -> Result<Login, RefreshFailure> {
        let (seat_owned, spent, store) = (seat.to_string(), spent.clone(), self.clone());
        let (mut cache, _, outcome) = self
            .update_file(on_locked, move |cf| match cf.get(&seat_owned) {
                Some(disk) if same_grant(disk, &spent) => {
                    let merged = with_local_fields(refreshed, disk);
                    store.inner.unsaved.note_tried(&seat_owned, &merged);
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
            RefreshCommit::Absent => {
                self.inner.unsaved.forget(seat);
                return Err(absent());
            }
            RefreshCommit::Written(merged) => {
                self.note_saved(seat);
                self.cache_renewed(&mut cache, provider, seat, *merged, starts_trial);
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

/// One step of a seat's cooldown.
#[derive(Clone, Copy)]
struct CooldownStep {
    /// Failures in a row, this one included.
    consecutive: u32,
    millis: u64,
}

/// Shows in [`SeatRefresh::waiting_save`] that a renewed token waits for the
/// locked credentials file, until this is dropped.
struct SaveWait {
    refresh: Arc<SeatRefresh>,
    replaces: Arc<IssuedToken>,
}

impl SaveWait {
    fn new(refresh: Arc<SeatRefresh>, spent: &Arc<IssuedToken>) -> Self {
        Self {
            refresh,
            replaces: spent.clone(),
        }
    }

    fn on_locked(&self) -> impl Fn() + Send + 'static {
        let (refresh, replaces) = (self.refresh.clone(), self.replaces.clone());
        move || {
            refresh.waiting_save.send_if_modified(|waiting| {
                let is_new = waiting.is_none();
                waiting.get_or_insert_with(|| WaitingSave {
                    since_ms: epoch_ms_now(),
                    replaces: replaces.clone(),
                    is_overdue: false,
                });
                is_new
            });
        }
    }

    fn note_overdue(&self) {
        self.refresh.waiting_save.send_modify(|waiting| {
            if let Some(waiting) = waiting {
                waiting.is_overdue = true;
            }
        });
    }
}

impl Drop for SaveWait {
    fn drop(&mut self) {
        self.refresh.waiting_save.send_replace(None);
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
    /// The login was renewed, and its new token waits for the locked
    /// credentials file.
    WaitsToBeSaved,
    /// The process is stopping, and no request that it still waits for needs
    /// the renewal.
    HeldBack,
}

impl RefreshFailure {
    /// [`Self::into_error`] for a request. The text of a file failure can name
    /// the home directory, and a request's error is logged.
    pub(super) fn into_request_error(self, provider: &str, seat: &str) -> Error {
        match self {
            Self::Store(
                OAuthError::Io(_)
                | OAuthError::NotPermitted(_)
                | OAuthError::CorruptedFile { .. }
                | OAuthError::SchemaMismatch { .. },
            ) => Error::from(OAuthError::RenewalNotSaved),
            failure => failure.into_error(provider, seat),
        }
    }

    /// The error in full, as the operator's own refresh shows it.
    pub(super) fn into_error(self, provider: &str, seat: &str) -> Error {
        match self {
            Self::Store(err) => Error::from(err),
            Self::Flow(err) => refresh_failure_error(seat, err),
            Self::Cooldown { remaining } => refresh_unavailable(provider, remaining),
            Self::CallSpent | Self::WaitsToBeSaved | Self::HeldBack => {
                refresh_unavailable(provider, 1)
            }
        }
    }

    const fn outcome(&self, access_expired: bool) -> RefreshOutcome {
        match self {
            Self::Store(err) | Self::Flow(err) => classify_refresh_failure(err, access_expired),
            Self::Cooldown { .. } | Self::CallSpent | Self::WaitsToBeSaved => {
                RefreshOutcome::Transient { access_expired }
            }
            Self::HeldBack => RefreshOutcome::HeldBack,
        }
    }

    /// The cause when only a fresh login of the seat cures this failure.
    pub(super) const fn relogin_cause(&self) -> Option<DefinitiveCause> {
        match self.outcome(false) {
            RefreshOutcome::Definitive(cause) => Some(cause),
            _ => None,
        }
    }
}

/// Whether a passing failure of the renewal of `spent` pauses the login `held`
/// now: the same one, or one stored meanwhile that would call the failing
/// endpoint at once. Another one stored meanwhile is not paused for a failure
/// that was not its own, so it can make one more call once it is rejected or
/// comes due.
fn is_paused_by(held: &TokenRecord, spent: &TokenRecord) -> bool {
    let is_the_same =
        held.access_token == spent.access_token && held.refresh_token == spent.refresh_token;
    is_the_same || held.is_due(unix_now())
}

/// Whether a caller that saw `seen` takes a final refusal of `current`'s renewal
/// as its own: one since then, or one that was left to it.
fn is_refused_for(seen: &SeenToken, current: &Arc<IssuedToken>) -> bool {
    seen.was_refused_since(current) || current.leaves_refusal_to(token_scope::began())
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
/// degraded store may clear without a re-login. A transient failure of a
/// token call starts the seat's cooldown; a definitive one never does.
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
        OAuthError::Io(_)
        | OAuthError::NotPermitted(_)
        | OAuthError::CorruptedFile { .. }
        | OAuthError::SchemaMismatch { .. } => "credentials_file",
        _ => "other",
    }
}

/// Class-only cooldown failure reason for the retained `last_error` and
/// the observability log field. Provider refresh errors format as
/// `"{status} {url}"` (the token-endpoint URL is vendor infrastructure,
/// not a secret, but the log-hygiene posture is class-only), so this
/// derives a bounded label from the coarse failure class plus the leading
/// HTTP status and drops the URL entirely: `"token_endpoint 503"`,
/// `"network"`, `"credentials_file"`. The output is a small fixed
/// vocabulary, so no length cap or control-char stripping is needed.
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
pub(super) fn same_grant(a: &TokenRecord, b: &TokenRecord) -> bool {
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
fn changed_seats(before: &CredentialsFile, after: &CredentialsFile) -> ChangedLogins {
    let records: BTreeSet<String> = before
        .providers
        .keys()
        .chain(after.providers.keys())
        .filter(|seat| before.providers.get(*seat) != after.providers.get(*seat))
        .cloned()
        .collect();
    let is_same_grant = |seat: &String| match (before.get(seat), after.get(seat)) {
        (Some(before), Some(after)) => same_grant(before, after),
        _ => false,
    };
    let grants = records.iter().filter(|seat| !is_same_grant(seat));
    ChangedLogins {
        grants: grants.cloned().collect(),
        records,
    }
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

#[cfg(test)]
#[path = "unrenewed_token_tests.rs"]
mod unrenewed_token_tests;
