//! What the store remembers about each token it holds, and the cache that
//! keeps a token and that memory together. In memory only.

use std::collections::BTreeMap;
use std::ops::Deref;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use crate::oauth::types::{CredentialsFile, TokenRecord};

use super::OAuthStore;
use super::refresh::same_grant;

/// How long a token obtained because of a rejection stays on trial without
/// serving a request, in seconds.
const TRIAL_SECS: u64 = 60;

/// One token the store holds or held. Carries no token value and nothing
/// derived from one: a request compares the object, not the token.
#[derive(Debug, Default)]
pub struct IssuedToken(Mutex<Standing>);

#[derive(Debug, Default)]
struct Standing {
    /// Set when the token was obtained because the one before it was
    /// rejected, until it serves.
    trial: Option<Trial>,
    is_replaced: bool,
    /// How often the token endpoint finally refused to renew the token.
    refusals: u64,
    unheard_refusal: Option<UnheardRefusal>,
    /// An upstream rejected the token, and it has served nothing since.
    is_rejected: bool,
}

/// A final refusal whose requester had left when it came. When it was taken is
/// kept, because a request that began before may have passed the router before
/// the login was set aside.
#[derive(Debug)]
struct UnheardRefusal {
    /// When a later caller took it as its own, if one has.
    taken_at: Option<Instant>,
}

#[derive(Debug)]
struct Trial {
    /// Unix seconds, the store's clock.
    since: u64,
    /// The token was taken from the credentials file, so the reload that
    /// reports it ends the trial. A renewed token stays on trial.
    ends_at_reload: bool,
}

impl IssuedToken {
    fn standing(&self) -> MutexGuard<'_, Standing> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Put the token on trial from `now`; see [`Trial::ends_at_reload`].
    pub(super) fn start_trial(&self, now: u64, ends_at_reload: bool) {
        self.standing().trial = Some(Trial {
            since: now,
            ends_at_reload,
        });
    }

    /// A reload has reported the token.
    pub(super) fn note_reload(&self) {
        self.standing().trial.take_if(|trial| trial.ends_at_reload);
    }

    /// Whether the token was obtained because of a rejection and has served
    /// nothing since, however long ago that was.
    pub(super) fn is_unproven(&self) -> bool {
        self.standing().trial.is_some()
    }

    /// Whether a rejection of the token at `now` stands without a renewal.
    /// A clock set back to before the trial began ends it.
    pub(super) fn is_on_trial(&self, now: u64) -> bool {
        self.standing()
            .trial
            .as_ref()
            .and_then(|trial| now.checked_sub(trial.since))
            .is_some_and(|age| age < TRIAL_SECS)
    }

    /// The token served a request.
    pub fn mark_served(&self) {
        let mut standing = self.standing();
        standing.trial = None;
        standing.is_rejected = false;
    }

    /// Whether another token, or none, has taken this one's place.
    pub fn is_replaced(&self) -> bool {
        self.standing().is_replaced
    }

    /// How often the renewal of the token was finally refused. A caller that
    /// saw a lower count when it got the token takes the refusal as its own.
    pub fn refusals(&self) -> u64 {
        self.standing().refusals
    }

    /// The renewal was finally refused. Unless its requester hears of it, the
    /// refusal is left for the next caller that would renew the token.
    pub(super) fn note_refusal(&self) {
        let mut standing = self.standing();
        standing.refusals += 1;
        standing.unheard_refusal = Some(UnheardRefusal { taken_at: None });
    }

    /// The caller that asked for a renewal got its outcome.
    pub(super) fn note_outcome_heard(&self) {
        self.standing().unheard_refusal = None;
    }

    /// Whether a refusal was left that no caller has taken, or one took after
    /// the calling request `began`: that request may have passed the router
    /// before the login was set aside.
    pub(super) fn leaves_refusal_to(&self, began: Option<Instant>) -> bool {
        self.standing()
            .unheard_refusal
            .as_ref()
            .is_some_and(|left| {
                left.taken_at
                    .is_none_or(|taken_at| began.is_some_and(|began| began < taken_at))
            })
    }

    /// A caller takes the refusal that was left, if there is one.
    pub(super) fn take_refusal(&self) {
        if let Some(left) = &mut self.standing().unheard_refusal {
            left.taken_at.get_or_insert_with(Instant::now);
        }
    }

    pub(super) fn note_rejection(&self) {
        self.standing().is_rejected = true;
    }

    /// Whether an upstream rejected the token and it has served nothing since.
    pub(super) fn is_rejected(&self) -> bool {
        self.standing().is_rejected
    }

    /// Forget what was about the refresh token beside this token, which was
    /// replaced or has worked since.
    pub(super) fn forget_renewals(&self) {
        let mut standing = self.standing();
        standing.refusals = 0;
        standing.unheard_refusal = None;
    }

    fn mark_replaced(&self) {
        self.standing().is_replaced = true;
    }
}

/// Who changed the credentials file last, as far as this store knows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum LastChange {
    /// Not known to be this store.
    #[default]
    Others,
    /// This store: nobody else's change was found since a reload.
    Own,
    /// Somebody else, and no reload has met the change yet. The cache can hold
    /// it already, so a comparison with the file alone would miss it.
    OthersUnreported,
}

/// The credentials file as last read or written, with the renewed logins that
/// are not saved yet in it ([`OAuthStore::meet`]), and the [`IssuedToken`] of
/// each login. Only [`OAuthStore::cache_file`] changes the logins.
pub(super) struct TokenCache {
    file: CredentialsFile,
    issued: BTreeMap<String, Arc<IssuedToken>>,
    last_change: LastChange,
}

impl TokenCache {
    pub(super) fn new(file: CredentialsFile) -> Self {
        let issued = file
            .providers
            .keys()
            .map(|seat| (seat.clone(), Arc::default()))
            .collect();
        Self {
            file,
            issued,
            last_change: LastChange::default(),
        }
    }

    /// Whether `file` holds other logins than the cache.
    pub(super) fn differs_from(&self, file: &CredentialsFile) -> bool {
        self.file.providers != file.providers
    }

    /// Somebody else's change was found ahead of the reload that reports it.
    pub(super) const fn note_others_change(&mut self) {
        self.last_change = LastChange::OthersUnreported;
    }

    /// This store wrote the file.
    pub(super) fn note_own_write(&mut self) {
        if self.last_change != LastChange::OthersUnreported {
            self.last_change = LastChange::Own;
        }
    }

    /// A reload read the file, which `is_unchanged` against the cache. Returns
    /// whether it found what this store itself wrote last.
    pub(super) fn note_read(&mut self, is_unchanged: bool) -> bool {
        let is_own = is_unchanged && self.last_change == LastChange::Own;
        if !is_own {
            self.last_change = LastChange::Others;
        }
        is_own
    }

    /// `seat`'s record and its token's [`IssuedToken`].
    pub(super) fn login(&self, seat: &str) -> Option<(TokenRecord, Arc<IssuedToken>)> {
        Some((self.file.get(seat)?.clone(), self.issued.get(seat)?.clone()))
    }

    /// Hold `next`, and return the seats whose access token it replaced or
    /// removed. A login that keeps its access token keeps its
    /// [`IssuedToken`].
    fn replace(&mut self, next: CredentialsFile) -> Vec<String> {
        let mut kept = std::mem::take(&mut self.issued);
        let replaced: Vec<String> = kept
            .keys()
            .filter(|seat| {
                self.file.get(seat).map(|record| &record.access_token)
                    != next.get(seat).map(|record| &record.access_token)
            })
            .cloned()
            .collect();
        for seat in &replaced {
            if let Some(token) = kept.remove(seat) {
                token.mark_replaced();
            }
        }
        // The refresh token can change alone.
        for (seat, token) in &kept {
            let refresh_token =
                |file: &CredentialsFile| file.get(seat).map(|record| record.refresh_token.clone());
            if refresh_token(&self.file) != refresh_token(&next) {
                token.forget_renewals();
            }
        }
        self.issued = next
            .providers
            .keys()
            .map(|seat| (seat.clone(), kept.remove(seat).unwrap_or_default()))
            .collect();
        self.file = next;
        replaced
    }
}

#[cfg(any(test, feature = "test-utils"))]
impl TokenCache {
    /// Let `seconds` of `seat`'s token pass. The clock does this without a
    /// write of the cache, so nothing the store remembers changes.
    pub(super) fn age_for_tests(&mut self, seat: &str, seconds: u64) {
        let record = self.file.providers.get_mut(seat).expect("a stored login");
        record.obtained_at_unix -= seconds;
        record.expires_at_unix -= seconds;
    }
}

impl Deref for TokenCache {
    type Target = CredentialsFile;

    fn deref(&self) -> &CredentialsFile {
        &self.file
    }
}

impl OAuthStore {
    /// Every write of the cache goes through here. A login whose access token
    /// `next` replaces or removes has its [`IssuedToken`] marked replaced and
    /// its refresh cooldown cleared, since that was about the old token. So is
    /// the failure of its renewal, for a login changed in any way that a token
    /// endpoint decides, and an unsaved login ends where `next` holds
    /// another one or none.
    pub(super) fn cache_file(&self, cache: &mut TokenCache, next: CredentialsFile) {
        for (seat, held) in &cache.file.providers {
            if !next.get(seat).is_some_and(|new| same_grant(held, new)) {
                self.forget_renewal_failure(seat);
                self.inner.unsaved.forget_unless(seat, next.get(seat));
            }
        }
        for seat in cache.replace(next) {
            self.clear_cooldown(&seat);
        }
    }

    /// [`Self::cache_file`] with `record` for `seat` and every other login as
    /// it is cached.
    pub(super) fn cache_login(&self, cache: &mut TokenCache, seat: &str, record: TokenRecord) {
        let mut next = CredentialsFile::clone(cache);
        next.upsert(seat, record);
        self.cache_file(cache, next);
    }
}
