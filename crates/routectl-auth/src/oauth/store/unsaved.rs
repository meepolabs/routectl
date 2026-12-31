//! The renewed logins that the credentials file does not hold yet. The cache
//! holds each of them, so every reader has it; this is what the store knows
//! about them beside that, and the one rule for who wins where the file meets
//! the cache. In memory only: the end of the process loses them.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::sync::{Mutex as AsyncMutex, Notify, OwnedMutexGuard, OwnedRwLockWriteGuard};

use crate::oauth::file_io::{self, Mutation, WriteDirective};
use crate::oauth::types::{CredentialsFile, TokenRecord};
use crate::oauth::{OAuthError, OAuthResult};

use super::refresh::{pause_secs, same_grant};
use super::renewal_failure::{RenewalFailure, RenewalFailureReason};
use super::{OAuthStore, TokenCache};

/// One renewed login that waits to be saved. It changes only under the write
/// guard of the cache.
struct UnsavedLogin {
    /// The grant the cache holds.
    renewed: TokenRecord,
    /// The grants the file can hold when nobody else changed the login: the one
    /// last found there and those this store tried to write since. A write
    /// that reported an error may have landed. At most three: [`OAuthStore::meet`]
    /// leaves two, and the renewal that follows it adds one.
    expected: Vec<TokenRecord>,
    failure: RenewalFailure,
}

#[derive(Default)]
struct Unsaved {
    /// By seat key.
    logins: BTreeMap<String, UnsavedLogin>,
    /// Writes that failed in a row.
    failed_saves: u32,
    /// Unix second, on the store's clock, before which no request starts a
    /// save.
    next_save_unix: u64,
}

#[derive(Default)]
pub(super) struct UnsavedLogins {
    state: Mutex<Unsaved>,
    /// Held by the one save that runs.
    turn: Arc<AsyncMutex<()>>,
    is_kept_running: AtomicBool,
    /// Told of each login that begins to wait or is renewed while it does.
    held: Notify,
}

impl UnsavedLogins {
    fn state(&self) -> MutexGuard<'_, Unsaved> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn contains(&self, seat: &str) -> bool {
        self.state().logins.contains_key(seat)
    }

    pub(super) fn failures(&self) -> BTreeMap<String, RenewalFailure> {
        self.state()
            .logins
            .iter()
            .map(|(seat, unsaved)| (seat.clone(), unsaved.failure))
            .collect()
    }

    /// The cache holds a renewed login that is not saved, and is not locked by
    /// the caller.
    pub(super) fn tell_held(&self) {
        self.held.notify_one();
    }

    /// The login of `seat` no longer waits. Returns whether it did.
    pub(super) fn forget(&self, seat: &str) -> bool {
        let mut state = self.state();
        let was_waiting = state.logins.remove(seat).is_some();
        if state.logins.is_empty() {
            *state = Unsaved::default();
        }
        was_waiting
    }

    /// The cache gets `next` for `seat`. An unsaved login it is not ends.
    pub(super) fn forget_unless(&self, seat: &str, next: Option<&TokenRecord>) {
        let stays = self
            .state()
            .logins
            .get(seat)
            .is_some_and(|unsaved| next.is_some_and(|next| same_grant(&unsaved.renewed, next)));
        if !stays {
            self.forget(seat);
        }
    }

    /// `record` is about to be written in the place of an unsaved login.
    pub(super) fn note_tried(&self, seat: &str, record: &TokenRecord) {
        if let Some(unsaved) = self.state().logins.get_mut(seat) {
            unsaved.expected.push(record.clone());
        }
    }

    /// Let the next request start a save.
    pub(super) fn end_pause(&self) {
        let mut state = self.state();
        state.failed_saves = 0;
        state.next_save_unix = 0;
    }

    /// Whether `file` holds an unsaved login, as [`OAuthStore::meet`] puts it
    /// there.
    fn has_one_in(&self, file: &CredentialsFile) -> bool {
        self.state().logins.iter().any(|(seat, unsaved)| {
            file.get(seat)
                .is_some_and(|record| same_grant(record, &unsaved.renewed))
        })
    }
}

#[cfg(any(test, feature = "test-utils"))]
impl UnsavedLogins {
    pub(super) fn age_for_tests(&self, seat: &str, seconds: u64) {
        if let Some(unsaved) = self.state().logins.get_mut(seat) {
            for record in unsaved.expected.iter_mut().chain([&mut unsaved.renewed]) {
                record.obtained_at_unix -= seconds;
                record.expires_at_unix -= seconds;
            }
        }
    }
}

#[cfg(test)]
impl UnsavedLogins {
    pub(super) fn expected_for_tests(&self, seat: &str) -> usize {
        self.state().logins[seat].expected.len()
    }

    pub(super) async fn turn_for_tests(&self) -> OwnedMutexGuard<()> {
        self.turn.clone().lock_owned().await
    }

    /// Have the store be one of a command, which ends soon.
    pub(super) fn end_soon_for_tests(&self) {
        self.is_kept_running.store(false, Ordering::Relaxed);
    }

    pub(super) fn is_saving_for_tests(&self) -> bool {
        self.turn.try_lock().is_err()
    }
}

/// After how long a stop goes on without its last save, whatever holds that up:
/// a save that runs already, a locked file or the disk. A write that has begun
/// is not ended by it, and the end of the process waits for that one.
const LAST_SAVE_WAIT: Duration = Duration::from_secs(1);

impl OAuthStore {
    /// Have a renewed login that cannot be saved serve from memory and be saved
    /// later. For a process that goes on after a renewal: in any other one the
    /// login would be lost behind a success, so there every use of it fails.
    pub fn keep_running(&self) {
        let is_kept_running = &self.inner.unsaved.is_kept_running;
        is_kept_running.store(true, Ordering::Relaxed);
    }

    /// Wait until a renewed login is in use from memory because it could not be
    /// saved: no change of the file tells of it. One since the last call that
    /// returned counts, and several count as one. For one caller.
    pub async fn renewed_unsaved(&self) {
        self.inner.unsaved.held.notified().await;
    }

    pub(super) fn is_kept_running(&self) -> bool {
        let is_kept_running = &self.inner.unsaved.is_kept_running;
        is_kept_running.load(Ordering::Relaxed)
    }

    /// Wait for every renewal that still runs, and fail if a renewed login is not
    /// in the file. A command calls it before it ends with success, because its
    /// end would lose that login: also when another login answered instead.
    pub async fn finish_renewals(&self) -> OAuthResult<()> {
        let renewals: Vec<_> = self
            .inner
            .refresh_locks
            .lock()
            .expect("refresh_locks mutex poisoned")
            .values()
            .map(|refresh| refresh.lock.clone())
            .collect();
        for renewal in renewals {
            let _ended = renewal.lock().await;
        }
        if self.inner.unsaved.failures().is_empty() {
            Ok(())
        } else {
            Err(OAuthError::RenewalNotSaved)
        }
    }

    /// Settle who wins where `file`, as just read, meets the cache. Every file
    /// that is cached, adopted from or written back goes through here first.
    /// The caller has the write guard of the cache.
    ///
    /// While the file holds a grant that is expected there, the unsaved login
    /// stands: it is put into `file` with the locally kept fields found there,
    /// so whatever writes `file` saves it. Any other grant is a newer login and
    /// a missing one a logout: `file` stays as it is, and caching it ends the
    /// unsaved login. One that `file` holds already is saved.
    pub(super) fn meet(&self, file: &mut CredentialsFile) {
        self.note_saved_in(file);
        for (seat, unsaved) in &mut self.inner.unsaved.state().logins {
            let Some(stored) = file.get(seat).cloned() else {
                continue;
            };
            if !unsaved.expected.iter().any(|own| same_grant(own, &stored)) {
                continue;
            }
            let merged = TokenRecord {
                session_id: stored.session_id.clone(),
                cloud_project_id: stored.cloud_project_id.clone(),
                ..unsaved.renewed.clone()
            };
            unsaved.expected = vec![stored, merged.clone()];
            file.upsert(seat, merged);
        }
    }

    /// Note each unsaved login that `file`, as it is on disk, holds.
    pub(super) fn note_saved_in(&self, file: &CredentialsFile) {
        let is_saved = |seat: &String, unsaved: &UnsavedLogin| {
            file.get(seat)
                .is_some_and(|stored| same_grant(stored, &unsaved.renewed))
        };
        let saved: Vec<String> = {
            let state = self.inner.unsaved.state();
            let logins = state.logins.iter();
            logins
                .filter(|(seat, unsaved)| is_saved(seat, unsaved))
                .map(|(seat, _)| seat.clone())
                .collect()
        };
        for seat in saved {
            self.note_saved(&seat);
        }
    }

    /// The file holds the login of `seat` as it was last renewed.
    pub(super) fn note_saved(&self, seat: &str) {
        if self.inner.unsaved.forget(seat) {
            tracing::info!(provider = %provider_of(seat), seat = %seat, "renewed login saved");
        }
    }

    /// Note that `renewed`, which takes the place of `spent` in the cache,
    /// could not be saved because of `err`. It goes on with what is known of
    /// `spent` when that was not saved either.
    pub(super) fn note_unsaved(
        &self,
        seat: &str,
        spent: &TokenRecord,
        renewed: &TokenRecord,
        err: &OAuthError,
    ) {
        let reason = RenewalFailureReason::of_save(err);
        let failing_since_ms = self.refresh_of(seat).failing_since_ms();
        let is_news = {
            let mut state = self.inner.unsaved.state();
            let before = state.logins.remove(seat);
            let is_news = before
                .as_ref()
                .is_none_or(|before| before.failure.reason != reason);
            let (expected, since_ms) = before.map_or_else(
                || (vec![spent.clone(), renewed.clone()], failing_since_ms),
                |before| (before.expected, before.failure.since_ms),
            );
            let unsaved = UnsavedLogin {
                renewed: renewed.clone(),
                expected,
                failure: RenewalFailure { since_ms, reason },
            };
            state.logins.insert(seat.to_string(), unsaved);
            self.begin_pause(&mut state);
            is_news
        };
        if is_news {
            self.warn_not_saved(seat, reason);
        }
    }

    fn note_failed_save(&self, err: &OAuthError) {
        let reason = RenewalFailureReason::of_save(err);
        let mut changed = Vec::new();
        {
            let mut state = self.inner.unsaved.state();
            if state.logins.is_empty() {
                return;
            }
            self.begin_pause(&mut state);
            for (seat, unsaved) in &mut state.logins {
                if std::mem::replace(&mut unsaved.failure.reason, reason) != reason {
                    changed.push(seat.clone());
                }
            }
        }
        for seat in changed {
            self.warn_not_saved(&seat, reason);
        }
    }

    fn begin_pause(&self, state: &mut Unsaved) {
        state.failed_saves = state.failed_saves.saturating_add(1);
        state.next_save_unix = self.now().saturating_add(pause_secs(state.failed_saves));
    }

    /// The text of the failure can name the home directory and stays out.
    fn warn_not_saved(&self, seat: &str, reason: RenewalFailureReason) {
        let ending = if self.is_kept_running() {
            "it is used from memory and saved once credentials.json can be written"
        } else {
            "its new token is dropped"
        };
        tracing::warn!(
            provider = %provider_of(seat),
            seat = %seat,
            failure_class = reason.as_str(),
            "renewed login could not be saved; {ending}"
        );
    }

    fn is_save_wanted(&self, seat: &str) -> bool {
        let state = self.inner.unsaved.state();
        state.logins.contains_key(seat) && self.now() >= state.next_save_unix
    }

    /// Start a save for a request that uses the login of `seat` and does not
    /// wait for it: when the login is unsaved, no save runs and the pause after
    /// the last one is over.
    pub(super) fn start_save(&self, seat: &str) {
        if !self.is_save_wanted(seat) {
            return;
        }
        let Ok(turn) = self.inner.unsaved.turn.clone().try_lock_owned() else {
            return;
        };
        // The save that had the turn until now may have failed since.
        if self.is_save_wanted(seat) {
            let store = self.clone();
            tokio::spawn(async move { store.save(turn).await });
        }
    }

    /// Try to save the login of `seat`, if it is unsaved, whatever the pause. A
    /// save that runs already is waited for in the place of one of its own.
    pub(super) async fn save_now(&self, seat: &str) {
        if !self.inner.unsaved.contains(seat) {
            return;
        }
        let turn = self.inner.unsaved.turn.clone();
        if let Ok(turn) = turn.clone().try_lock_owned() {
            self.save(turn).await;
        } else {
            let _ended = turn.lock().await;
        }
    }

    /// Try once more to save every unsaved login, for a process that ends. The
    /// caller goes on after a second at the latest. A failure is not logged: the
    /// log has said that the login is not saved, and there is no later save to
    /// promise.
    pub async fn save_before_exit(&self) {
        let last_save = async {
            let _turn = self.inner.unsaved.turn.clone().lock_owned().await;
            self.write_unsaved(LAST_SAVE_WAIT).await
        };
        let _ = tokio::time::timeout(LAST_SAVE_WAIT, last_save).await;
    }

    async fn save(&self, _turn: OwnedMutexGuard<()>) {
        if let Err(err) = self.write_unsaved(self.lock_wait()).await {
            self.note_failed_save(&err);
        }
    }

    /// Write every unsaved login that stands, and take what the file holds
    /// then: it can be another login. One that is missing there was logged out:
    /// it does not wait any more, and the reload that reports the logout takes
    /// it out of the cache. The caller has the turn.
    async fn write_unsaved(&self, lock_wait: Duration) -> OAuthResult<()> {
        let seats: Vec<String> = self.inner.unsaved.failures().into_keys().collect();
        if seats.is_empty() {
            return Ok(());
        }
        let store = self.clone();
        let (mut cache, file, ()) = self
            .update_file_within(
                lock_wait,
                || {},
                move |file| Mutation {
                    directive: if store.inner.unsaved.has_one_in(file) {
                        WriteDirective::Write
                    } else {
                        WriteDirective::Skip
                    },
                    report: (),
                },
            )
            .await?;
        for seat in seats {
            match file.get(&seat) {
                Some(stored) => self.adopt(&mut cache, &seat, stored.clone(), false),
                None => {
                    self.inner.unsaved.forget(&seat);
                }
            }
        }
        Ok(())
    }

    /// Read the file to cache it, or a login of it, under the guard it comes
    /// with; `None` when there is no file.
    pub(super) async fn load_file(
        &self,
    ) -> OAuthResult<(OwnedRwLockWriteGuard<TokenCache>, Option<CredentialsFile>)> {
        let (cache, mut file) = file_io::load_for_cache(&self.inner.path, &self.inner.file).await?;
        if let Some(file) = &mut file {
            self.meet(file);
        }
        Ok((cache, file))
    }
}

/// The provider in a seat key.
fn provider_of(seat: &str) -> &str {
    seat.split_once('#').map_or(seat, |(provider, _)| provider)
}
